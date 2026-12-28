use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;

use crate::cli::AuditOptions;
use crate::json::JsonParser;
use crate::style::{self, Cell, Theme};

use super::scan::{AuditCache, scan_sessions, scan_sessions_with_cache};
use super::{AuditBucket, AuditSummary, Piped, collect_jsonl_files, parse_iso8601_utc};

pub fn load_summary(since_secs: Option<u64>) -> AuditSummary {
    let mut cache = AuditCache::default();
    load_summary_with_cache(since_secs, &mut cache)
}

pub fn load_summary_with_cache(since_secs: Option<u64>, cache: &mut AuditCache) -> AuditSummary {
    load_summary_inner(
        since_secs.map(|d| crate::telemetry::now_secs().saturating_sub(d)),
        false,
        Some(200),
        cache,
    )
}

pub fn load_summary_full(cutoff: Option<u64>, exclude_undated: bool) -> AuditSummary {
    let mut cache = AuditCache::default();
    load_summary_inner(cutoff, exclude_undated, None, &mut cache)
}

fn load_summary_inner(
    cutoff: Option<u64>,
    exclude_undated: bool,
    sample_limit: Option<usize>,
    cache: &mut AuditCache,
) -> AuditSummary {
    let (by_agent, by_model, mut samples, runner_candidates, files_scanned, now) =
        scan_sessions_with_cache(cutoff, exclude_undated, None, cache);

    let mut adopted = 0usize;
    let mut bypasses = 0usize;
    let mut piped = Piped::default();
    let mut git_checks = 0;
    let mut exact = 0;
    for b in by_agent.values() {
        adopted += b.adopted();
        bypasses += b.bypasses();
        piped.merge(&b.piped);
        git_checks += b.git_checks;
        exact += b.exact();
    }
    let total = adopted + bypasses;
    let adoption_pct = if total == 0 {
        0.0
    } else {
        (adopted as f64 / total as f64) * 100.0
    };

    let mut agents: Vec<(String, usize, usize, f64)> = by_agent
        .into_iter()
        .filter(|(_, b)| b.total() > 0)
        .map(|(k, b)| (k, b.adopted(), b.total(), b.adoption_pct()))
        .collect();
    agents.sort_by_key(|a| std::cmp::Reverse(a.2));

    let mut models: Vec<(String, usize, usize, f64)> = by_model
        .into_iter()
        .filter(|(_, b)| b.total() > 0)
        .map(|(k, b)| (k, b.adopted(), b.total(), b.adoption_pct()))
        .collect();
    models.sort_by_key(|a| std::cmp::Reverse(a.2));

    samples.sort_by_key(|s| s.ts.unwrap_or(0));
    if let Some(limit) = sample_limit
        && samples.len() > limit
    {
        samples.drain(..samples.len() - limit);
    }
    let recent_bypasses: Vec<String> = samples
        .iter()
        .rev()
        .take(100)
        .map(|s| {
            let age =
                s.ts.map(|t| format!("{:>7} ", crate::telemetry::fmt_age(t, now)))
                    .unwrap_or_default();
            format!("{age}[{}/{}] ({}) {}", s.agent, s.model, s.kind, s.cmd)
        })
        .collect();

    AuditSummary {
        files_scanned,
        adopted,
        bypasses,
        adoption_pct,
        by_agent: agents,
        by_model: models,
        bypass_samples: samples,
        recent_bypasses,
        runner_candidates,
        piped,
        git_checks,
        exact,
    }
}

fn codex_usage(line: &str) -> Option<(Option<u64>, [u64; 3])> {
    if !line.contains("\"total_token_usage\"") {
        return None;
    }
    let record = JsonParser::parse(line).ok()?;
    let payload = record.get("payload")?;
    if record.get("type")?.as_str()? != "event_msg"
        || payload.get("type")?.as_str()? != "token_count"
    {
        return None;
    }
    let usage = payload.get("info")?.get("total_token_usage")?;
    let counter = |key| {
        let value = usage.get(key)?.as_f64()?;
        (value >= 0.0 && value.fract() == 0.0 && value < u64::MAX as f64).then_some(value as u64)
    };
    let input = counter("input_tokens")?;
    let cached = counter("cached_input_tokens")?;
    let output = counter("output_tokens")?;
    let timestamp = record
        .get("timestamp")
        .and_then(|value| value.as_str())
        .and_then(parse_iso8601_utc);
    Some((timestamp, [input.checked_sub(cached)?, cached, output]))
}

fn format_usage_tokens(tokens: u128) -> String {
    let digits = tokens.to_string();
    let mut exact = String::new();
    for (index, digit) in digits.bytes().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            exact.push(',');
        }
        exact.push(char::from(digit));
    }

    let (unit, suffix) = match tokens {
        0..1_000_000 => return exact,
        1_000_000..999_995_000 => (1_000_000, 'M'),
        _ => (1_000_000_000, 'B'),
    };
    let hundredth = unit / 100;
    let rounded = tokens / hundredth + u128::from(tokens % hundredth >= hundredth / 2);
    format!("{}.{:02}{suffix} ({exact})", rounded / 100, rounded % 100)
}

fn run_cost_audit(opts: &AuditOptions, cutoff: Option<u64>) -> Result<(), String> {
    let dir = match env::var("TRM_AUDIT_DIR") {
        Ok(custom) => custom.strip_prefix("codex:").map(PathBuf::from),
        Err(_) => Some(crate::config::codex_home().join("sessions")),
    };
    let mut files = Vec::new();
    if let Some(dir) = dir {
        collect_jsonl_files(&dir, None, &mut files);
    }

    let mut totals = [0u128; 3];
    let mut files_with_usage = 0;
    let mut files_unreadable = 0;
    for path in &files {
        let Ok(file) = fs::File::open(path) else {
            files_unreadable += 1;
            continue;
        };
        let mut previous = [0; 3];
        let mut in_window = false;
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) => break,
                Ok(_) => {}
                Err(_) => {
                    files_unreadable += 1;
                    break;
                }
            }
            // A row can hold output that is not UTF-8
            let Some((timestamp, counters)) = codex_usage(&String::from_utf8_lossy(&line)) else {
                continue;
            };
            // A repeated snapshot adds zero. Keep the previous baseline if counters regress.
            if counters
                .iter()
                .zip(previous)
                .any(|(&current, prior)| current < prior)
            {
                continue;
            }
            if cutoff.is_none_or(|cutoff| timestamp.is_some_and(|ts| ts >= cutoff)) {
                for ((total, current), prior) in totals.iter_mut().zip(counters).zip(previous) {
                    *total += u128::from(current - prior);
                }
                in_window = true;
            }
            previous = counters;
        }
        files_with_usage += usize::from(in_window);
    }

    let [uncached, cached, output] = totals;
    let input = uncached + cached;
    let files_scanned = files.len();
    if opts.json {
        let cutoff_json = cutoff.map_or_else(|| "null".to_string(), |ts| ts.to_string());
        let usage = if files_with_usage == 0 {
            "null".to_string()
        } else {
            format!(
                "{{\"input_tokens\":{input},\"cached_input_tokens\":{cached},\"uncached_input_tokens\":{uncached},\"output_tokens\":{output}}}"
            )
        };
        outln!(
            "{{\"agent\":\"codex\",\"since_cutoff_unix_secs\":{cutoff_json},\"files_scanned\":{files_scanned},\"files_with_usage\":{files_with_usage},\"files_unreadable\":{files_unreadable},\"usage\":{usage}}}"
        );
    } else {
        outln!("Codex token usage recorded in transcripts");
        if let Some(ts) = cutoff {
            outln!("  Since: Unix timestamp {ts} (UTC, inclusive)");
        } else {
            outln!("  Since: all retained history");
        }
        outln!("  Transcripts with usage in range: {files_with_usage}/{files_scanned}");
        if files_unreadable > 0 {
            outln!("  Transcripts with read errors: {files_unreadable}");
        }
        if files_with_usage == 0 {
            outln!("  No recorded usage found in range.");
        } else {
            outln!("  Total input tokens:    {}", format_usage_tokens(input));
            outln!("  Cached input tokens:   {}", format_usage_tokens(cached));
            outln!("  Uncached input tokens: {}", format_usage_tokens(uncached));
            outln!("  Output tokens:         {}", format_usage_tokens(output));
        }
    }
    Ok(())
}

pub fn run_audit(opts: &AuditOptions) -> Result<(), String> {
    if opts.context {
        return crate::context_audit::run(opts);
    }
    let cutoff = opts.since.cutoff(crate::telemetry::now_secs());
    if opts.cost {
        return run_cost_audit(opts, cutoff);
    }
    let (by_agent, by_model, mut samples, _, files_scanned, now) = scan_sessions(
        cutoff,
        opts.since.excludes_undated(),
        opts.agent_filter.as_deref(),
    );

    let mut total = AuditBucket::default();
    for b in by_agent.values() {
        total.trm_read += b.trm_read;
        total.cat += b.cat;
        total.head += b.head;
        total.tail += b.tail;
        total.sed_read += b.sed_read;
        total.trm_rg += b.trm_rg;
        total.rg += b.rg;
        total.grep += b.grep;
        total.trm_build += b.trm_build;
        total.swift += b.swift;
        total.cargo += b.cargo;
        total.trm_git += b.trm_git;
        total.git += b.git;
        total.git_checks += b.git_checks;
        total.trm_exact += b.trm_exact;
        total.trm_fs += b.trm_fs;
        total.ls += b.ls;
        total.ls_exact += b.ls_exact;
        total.find += b.find;
        total.saved += b.saved;
        total.find_own += b.find_own;
        total.rg_own += b.rg_own;
        total.piped.merge(&b.piped);
    }
    let output = by_agent
        .get("codex")
        .map(|b| b.output.clone())
        .unwrap_or_default();

    if opts.json {
        let cutoff_json = cutoff.map_or_else(|| "null".to_string(), |ts| ts.to_string());
        outln!(
            "{{\"files_scanned\":{},\"since_cutoff_unix_secs\":{cutoff_json},\"trm_read\":{},\"cat\":{},\"head\":{},\"tail\":{},\"sed_read\":{},\"trm_rg\":{},\"rg\":{},\"grep\":{},\"trm_build\":{},\"swift\":{},\"cargo\":{},\"trm_git\":{},\"git\":{},\"trm_fs\":{},\"ls\":{},\"find\":{},\"adopted\":{},\"bypasses\":{},\"total\":{},\"adoption_pct\":{:.1},\"piped\":{},\"git_checks\":{},\"exact\":{},\"ls_exact\":{},\"saved\":{},\"find_own\":{},\"rg_own\":{},\"codex_output\":{{\"calls\":{},\"tokens\":{},\"cut_calls\":{},\"hidden_tokens\":{}}}}}",
            files_scanned,
            total.trm_read,
            total.cat,
            total.head,
            total.tail,
            total.sed_read,
            total.trm_rg,
            total.rg,
            total.grep,
            total.trm_build,
            total.swift,
            total.cargo,
            total.trm_git,
            total.git,
            total.trm_fs,
            total.ls,
            total.find,
            total.adopted(),
            total.bypasses(),
            total.total(),
            total.adoption_pct(),
            total.piped.json(),
            total.git_checks,
            total.exact(),
            total.ls_exact,
            total.saved,
            total.find_own,
            total.rg_own,
            output.calls,
            output.tokens(),
            output.cut_calls,
            output.hidden_tokens
        );
        return Ok(());
    }

    let theme = Theme::detect();
    let adopt_pct = total.adoption_pct();
    outln!(
        "{}",
        theme.header_rule(
            "trm audit",
            &format!(
                "{} session logs scanned, {} tracked non-piped shell commands",
                files_scanned,
                total.total()
            )
        )
    );
    if let Some(ts) = cutoff {
        outln!("  Since: Unix timestamp {ts} (UTC, inclusive)");
    } else {
        outln!("  Since: all retained history");
    }
    outln!(
        "  {:<21} {:>6}  {}  {}  {}",
        theme.bold("Non-piped adoption:"),
        theme.bold(&total.adopted().to_string()),
        theme.pct_color(adopt_pct, &format!("{adopt_pct:>5.1}%")),
        theme.bar(adopt_pct, 12),
        theme.dim(&format!(
            "[read: {}, rg: {}, fs: {}, git: {}, build: {}]",
            total.trm_read, total.trm_rg, total.trm_fs, total.trm_git, total.trm_build
        ))
    );
    outln!(
        "  {:<21} {:>6}  {}",
        theme.dim("Bypassed (search/fs):"),
        total.rg + total.fs_bypasses(),
        theme.dim(&format!(
            "(rg: {}, ls: {}, find: {})",
            total.rg, total.ls, total.find
        ))
    );
    outln!(
        "  {:<21} {:>6}  {}",
        theme.dim("Bypassed (git/build):"),
        total.git + total.build_bypasses(),
        theme.dim(&format!(
            "(git: {}, swift: {}, cargo: {})",
            total.git, total.swift, total.cargo
        ))
    );

    if total.exact() > 0 {
        let own: String = [("find", total.find_own), ("rg", total.rg_own)]
            .iter()
            .filter(|(_, count)| *count > 0)
            .map(|(name, count)| format!(", Claude's own {name} {count}"))
            .collect();
        outln!(
            "  Exact output (outside adoption): {} (cat {}, head {}, tail {}, sed -n {}, grep {}, ls {}, through trm {}, saved or discarded {}{})",
            total.exact(),
            total.cat,
            total.head,
            total.tail,
            total.sed_read,
            total.grep,
            total.ls_exact,
            total.trm_exact,
            total.saved,
            own
        );
    }

    if total.git_checks > 0 {
        outln!("  Git checks (outside adoption): {}", total.git_checks);
    }

    if total.piped.total() > 0 {
        outln!(
            "  {:<21} {:>6}  {}",
            theme.dim("Piped (not in adoption):"),
            total.piped.total(),
            theme.dim(&format!("({})", total.piped.text()))
        );
    }

    if output.calls > 0 {
        let cut = if output.cut_calls == 0 {
            String::new()
        } else {
            format!(
                "; Codex cut {} of them ({:.1}%) and hid ~{} tokens",
                output.cut_calls,
                output.cut_calls as f64 * 100.0 / output.calls as f64,
                style::fmt_compact(output.hidden_tokens)
            )
        };
        outln!(
            "  Codex tool output: ~{} tokens in {} calls{cut}",
            style::fmt_compact(output.tokens()),
            output.calls
        );
    }

    if !by_agent.is_empty() {
        print_audit_table(&theme, "By agent", "agent", &by_agent)?;
    }

    let has_known_model = by_model
        .keys()
        .any(|k| !k.ends_with("/unknown") && k != "unknown");
    if opts.by_model || (has_known_model && by_model.len() > 1) {
        print_audit_table(
            &theme,
            "Transcript adoption by agent/model (non-piped)",
            "agent/model",
            &by_model,
        )?;
    }

    if opts.bypasses {
        outln!("\nRecent bypassed commands:");
        if samples.is_empty() {
            outln!("  None found.");
        } else {
            samples.sort_by_key(|s| s.ts.unwrap_or(0));
            for s in samples.iter().rev().take(20) {
                let preview = if s.cmd.len() > 96 {
                    let mut end = 93;
                    while end > 0 && !s.cmd.is_char_boundary(end) {
                        end -= 1;
                    }
                    format!("{}…", &s.cmd[..end])
                } else {
                    s.cmd.clone()
                };
                let age =
                    s.ts.map(|t| format!("{:>7} ", crate::telemetry::fmt_age(t, now)))
                        .unwrap_or_default();
                outln!(
                    "  - {age}[{}/{}] ({}) {}",
                    s.agent,
                    style::escape_controls(&s.model),
                    s.kind,
                    style::escape_controls(&preview)
                );
            }
        }
    }

    Ok(())
}

fn print_audit_table(
    theme: &Theme,
    title: &str,
    col_name: &str,
    map: &BTreeMap<String, AuditBucket>,
) -> Result<(), String> {
    outln!("\n{}", theme.bold(&format!("{title}:")));
    let mut rows_sorted: Vec<(&String, &AuditBucket)> =
        map.iter().filter(|(_, b)| b.total() > 0).collect();
    rows_sorted.sort_by_key(|a| std::cmp::Reverse(a.1.total()));
    if rows_sorted.is_empty() {
        outln!("  (no tracked commands)");
        return Ok(());
    }

    let headers: &[(&str, bool)] = &[
        (col_name, false),
        ("t.rd", true),
        ("t.rg", true),
        ("rg", true),
        ("t.fs", true),
        ("ls", true),
        ("fnd", true),
        ("t.gt", true),
        ("git", true),
        ("t.bd", true),
        ("swft", true),
        ("crgo", true),
        ("adopt%", false),
    ];

    let mut table_rows: Vec<Vec<Cell>> = Vec::with_capacity(rows_sorted.len());
    for (k, b) in rows_sorted {
        let p = b.adoption_pct();
        let p_plain = format!("{p:>5.1}%");
        let adopt_rendered = format!("{} {}", theme.pct_color(p, &p_plain), theme.bar(p, 8));
        let adopt_cell = Cell::styled(adopt_rendered, p_plain.chars().count() + 9, false);

        table_rows.push(vec![
            Cell::left(k.clone()),
            Cell::right(b.trm_read.to_string()),
            Cell::right(b.trm_rg.to_string()),
            Cell::right(b.rg.to_string()),
            Cell::right(b.trm_fs.to_string()),
            Cell::right(b.ls.to_string()),
            Cell::right(b.find.to_string()),
            Cell::right(b.trm_git.to_string()),
            Cell::right(b.git.to_string()),
            Cell::right(b.trm_build.to_string()),
            Cell::right(b.swift.to_string()),
            Cell::right(b.cargo.to_string()),
            adopt_cell,
        ]);
    }

    for line in style::render_table(theme, headers, &table_rows) {
        outln!("{line}");
    }
    Ok(())
}
