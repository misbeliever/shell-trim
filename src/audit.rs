use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::env;
use std::fs;
use std::hash::Hash;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::cli::AuditOptions;
use crate::json::JsonParser;
use crate::style::{self, Cell, Theme};

#[derive(Debug, Default, Clone)]
struct AuditBucket {
    trm_read: usize,
    cat: usize,
    head: usize,
    tail: usize,
    sed_read: usize,
    trm_rg: usize,
    rg: usize,
    grep: usize,
    trm_build: usize,
    swift: usize,
    cargo: usize,
    trm_git: usize,
    git: usize,
    trm_fs: usize,
    ls: usize,
    find: usize,
}

impl AuditBucket {
    fn read_bypasses(&self) -> usize {
        self.cat + self.head + self.tail + self.sed_read
    }

    fn search_bypasses(&self) -> usize {
        self.rg + self.grep
    }

    fn build_bypasses(&self) -> usize {
        self.swift + self.cargo
    }

    fn fs_bypasses(&self) -> usize {
        self.ls + self.find
    }

    fn adopted(&self) -> usize {
        self.trm_read + self.trm_rg + self.trm_build + self.trm_git + self.trm_fs
    }

    fn bypasses(&self) -> usize {
        self.read_bypasses()
            + self.search_bypasses()
            + self.build_bypasses()
            + self.git
            + self.fs_bypasses()
    }

    fn total(&self) -> usize {
        self.adopted() + self.bypasses()
    }

    fn adoption_pct(&self) -> f64 {
        let t = self.total();
        if t == 0 {
            0.0
        } else {
            (self.adopted() as f64 / t as f64) * 100.0
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadCmdKind {
    TrmRead,
    Cat,
    Head,
    Tail,
    SedRead,
    TrmRg,
    Rg,
    Grep,
    TrmBuild,
    Swift,
    Cargo,
    TrmGit,
    Git,
    TrmFs,
    Ls,
    Find,
    Runner(&'static str),
}

#[derive(Debug, Clone)]
pub struct BypassSample {
    pub ts: Option<u64>,
    pub agent: String,
    pub model: String,
    pub kind: &'static str,
    pub cmd: String,
}

#[derive(Debug, Default, Clone)]
pub struct AuditSummary {
    pub files_scanned: usize,
    pub adopted: usize,
    pub bypasses: usize,
    pub adoption_pct: f64,
    pub by_agent: Vec<(String, usize, usize, f64)>, // name, adopted, total, pct
    pub by_model: Vec<(String, usize, usize, f64)>, // name, adopted, total, pct
    pub bypass_samples: Vec<BypassSample>,
    pub recent_bypasses: Vec<String>,
    pub runner_candidates: BTreeMap<&'static str, usize>,
}

type ScanSessionsResult = (
    BTreeMap<String, AuditBucket>,
    BTreeMap<String, AuditBucket>,
    Vec<BypassSample>,
    BTreeMap<&'static str, usize>,
    usize,
    u64,
);

fn scan_sessions(
    cutoff: Option<u64>,
    exclude_undated: bool,
    agent_filter: Option<&str>,
) -> ScanSessionsResult {
    let home_path = crate::config::Config::home_dir();
    let now = crate::telemetry::now_secs();
    // An explicit cutoff uses transcript timestamps even for files restored with older mtimes.
    let file_cutoff = if exclude_undated { None } else { cutoff };

    let mut by_agent: BTreeMap<String, AuditBucket> = BTreeMap::new();
    let mut by_model: BTreeMap<String, AuditBucket> = BTreeMap::new();
    let mut samples: Vec<BypassSample> = Vec::new();
    let mut files_scanned = 0usize;
    let mut runner_candidates = BTreeMap::new();
    let mut calls = Calls::default();
    // Every event: a call before the cutoff still claims its own
    let hook_events = crate::telemetry::load_session_cmd_timestamps();

    let want_agent = |name: &str| -> bool { agent_filter.is_none_or(|f| f == name) };

    if let Ok(custom) = env::var("TRM_AUDIT_DIR") {
        if let Some((agent, dir)) = custom.split_once(':') {
            files_scanned += scan_dir(
                agent,
                Path::new(dir),
                file_cutoff,
                exclude_undated,
                &mut calls,
            );
        }
    } else {
        let dirs: &[(&str, PathBuf)] = &[
            ("codex", home_path.join(".codex").join("sessions")),
            ("claude", home_path.join(".claude").join("projects")),
            ("copilot", home_path.join(".copilot").join("session-state")),
            ("pi", home_path.join(".pi").join("agent").join("sessions")),
        ];
        for (agent, dir) in dirs {
            if want_agent(agent) && dir.exists() {
                files_scanned += scan_dir(agent, dir, file_cutoff, exclude_undated, &mut calls);
            }
        }
        if want_agent("agy") {
            let brain_dir = home_path
                .join(".gemini")
                .join("antigravity-cli")
                .join("brain");
            if let Ok(entries) = fs::read_dir(&brain_dir) {
                for entry in entries.flatten() {
                    let transcript = entry
                        .path()
                        .join(".system_generated")
                        .join("logs")
                        .join("transcript.jsonl");
                    if transcript.exists() && file_passes_cutoff(&transcript, file_cutoff) {
                        files_scanned += 1;
                        scan_file("agy", &transcript, true, exclude_undated, &mut calls);
                    }
                }
            }
        }
    }

    // Only now is it known when each call first ran. A call that only old files hold
    // stays out, as those files do
    for call in &mut calls.all {
        let early = cutoff.is_some_and(|c| call.ts.map_or(exclude_undated, |ts| ts < c));
        call.counted = call.recent && !early;
    }
    count_calls(
        &calls.all,
        &hook_events,
        &mut by_agent,
        &mut by_model,
        &mut samples,
        &mut runner_candidates,
    );

    (
        by_agent,
        by_model,
        samples,
        runner_candidates,
        files_scanned,
        now,
    )
}

pub fn load_summary(since_secs: Option<u64>) -> AuditSummary {
    load_summary_inner(
        since_secs.map(|d| crate::telemetry::now_secs().saturating_sub(d)),
        false,
        Some(200),
    )
}

pub fn load_summary_full(cutoff: Option<u64>, exclude_undated: bool) -> AuditSummary {
    load_summary_inner(cutoff, exclude_undated, None)
}

fn load_summary_inner(
    cutoff: Option<u64>,
    exclude_undated: bool,
    sample_limit: Option<usize>,
) -> AuditSummary {
    let (by_agent, by_model, mut samples, runner_candidates, files_scanned, now) =
        scan_sessions(cutoff, exclude_undated, None);

    let mut adopted = 0usize;
    let mut bypasses = 0usize;
    for b in by_agent.values() {
        adopted += b.adopted();
        bypasses += b.bypasses();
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
        Err(_) => Some(
            env::var_os("CODEX_HOME")
                .filter(|home| !home.is_empty())
                .map_or_else(
                    || crate::config::Config::home_dir().join(".codex"),
                    PathBuf::from,
                )
                .join("sessions"),
        ),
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
        for line in BufReader::new(file).lines() {
            let Ok(line) = line else {
                files_unreadable += 1;
                break;
            };
            let Some((timestamp, counters)) = codex_usage(&line) else {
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
        total.trm_fs += b.trm_fs;
        total.ls += b.ls;
        total.find += b.find;
    }

    if opts.json {
        let cutoff_json = cutoff.map_or_else(|| "null".to_string(), |ts| ts.to_string());
        outln!(
            "{{\"files_scanned\":{},\"since_cutoff_unix_secs\":{cutoff_json},\"trm_read\":{},\"cat\":{},\"head\":{},\"tail\":{},\"sed_read\":{},\"trm_rg\":{},\"rg\":{},\"grep\":{},\"trm_build\":{},\"swift\":{},\"cargo\":{},\"trm_git\":{},\"git\":{},\"trm_fs\":{},\"ls\":{},\"find\":{},\"adopted\":{},\"bypasses\":{},\"total\":{},\"adoption_pct\":{:.1}}}",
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
            total.adoption_pct()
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
                "{} session logs scanned, {} tracked shell commands",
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
        theme.bold("Adopted (trm):"),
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
        theme.dim("Bypassed (read):"),
        total.read_bypasses(),
        theme.dim(&format!(
            "(cat: {}, head: {}, tail: {}, sed -n: {})",
            total.cat, total.head, total.tail, total.sed_read
        ))
    );
    outln!(
        "  {:<21} {:>6}  {}",
        theme.dim("Bypassed (search/fs):"),
        total.search_bypasses() + total.fs_bypasses(),
        theme.dim(&format!(
            "(rg: {}, grep: {}, ls: {}, find: {})",
            total.rg, total.grep, total.ls, total.find
        ))
    );
    outln!(
        "  {:<21} {:>6}  {}",
        theme.dim("Bypassed (git/build):"),
        total.git + total.build_bypasses(),
        theme.dim(&format!(
            "(git: {}, swift/swiftc: {}, cargo: {})",
            total.git, total.swift, total.cargo
        ))
    );

    if !by_agent.is_empty() {
        print_audit_table(&theme, "By agent", "agent", &by_agent)?;
    }

    let has_known_model = by_model
        .keys()
        .any(|k| !k.ends_with("/unknown") && k != "unknown");
    if opts.by_model || (has_known_model && by_model.len() > 1) {
        print_audit_table(&theme, "By agent/model", "agent/model", &by_model)?;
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
                    s.model,
                    s.kind,
                    preview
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
        ("cat", true),
        ("hd", true),
        ("tl", true),
        ("sed", true),
        ("t.rg", true),
        ("rg", true),
        ("grp", true),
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
            Cell::right(b.cat.to_string()),
            Cell::right(b.head.to_string()),
            Cell::right(b.tail.to_string()),
            Cell::right(b.sed_read.to_string()),
            Cell::right(b.trm_rg.to_string()),
            Cell::right(b.rg.to_string()),
            Cell::right(b.grep.to_string()),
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

fn file_passes_cutoff(path: &Path, cutoff: Option<u64>) -> bool {
    let Some(c) = cutoff else {
        return true;
    };
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    let Ok(mtime) = meta.modified() else {
        return true;
    };
    let secs = mtime
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    secs >= c
}

pub(crate) fn collect_jsonl_files(dir: &Path, cutoff: Option<u64>, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_jsonl_files(&p, cutoff, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("jsonl")
            && file_passes_cutoff(&p, cutoff)
        {
            out.push(p);
        }
    }
}

fn session_id_for_transcript(agent: &str, path: &Path) -> Option<String> {
    match agent {
        "agy" | "antigravity" => path
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
            .and_then(|p| p.file_name())
            .map(|s| s.to_string_lossy().into_owned()),
        "claude" => path.file_stem().map(|s| s.to_string_lossy().into_owned()),
        _ => None,
    }
}

fn shell_words(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = cmd.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == '\\' && q == '"' {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            } else if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// The fingerprint `trm` logged if this call ran as a search in `cwd`. The command
/// goes through the hook rewrite and trm's own parser; anything the shell expands
/// differently gives another value, so the call stays uncredited.
fn search_identity(sub_cmd: &str, cwd: &str) -> Option<String> {
    let command =
        crate::hook::rewrite_shell_command(sub_cmd).unwrap_or_else(|| sub_cmd.to_string());
    let words = shell_words(&command);
    let trm = words
        .iter()
        .position(|w| w.rsplit('/').next() == Some("trm"))?;
    let Ok(crate::cli::Command::Search(search)) = crate::cli::parse(&words[trm + 1..]) else {
        return None;
    };
    let engine = if search.grep { "grep" } else { "rg" };
    crate::telemetry::logged_search_fingerprint(Path::new(cwd), engine, &search.rg_args)
}

fn event_matches_sub_cmd(
    expected_cmd: &str,
    identity: &str,
    sub_cmd: &str,
    cwd: Option<&str>,
) -> bool {
    let words = shell_words(sub_cmd);
    let mut idx = 0;
    while idx < words.len() {
        let w = words[idx].as_str();
        if (w.contains('=') && !w.starts_with('-')) || matches!(w, "env" | "command" | "time") {
            idx += 1;
        } else {
            break;
        }
    }
    if words.get(idx).map(|s| s.rsplit('/').next().unwrap_or(s)) == Some("trm") {
        idx += 1;
    }
    let args = words.get(idx + 1..).unwrap_or(&[]);
    match expected_cmd {
        "rg" => cwd
            .and_then(|cwd| search_identity(sub_cmd, cwd))
            .is_some_and(|expected| expected == identity),
        "git" | "cargo" | "swift" => identity
            .split_once(':')
            .is_none_or(|(_, sub)| sub.is_empty() || args.iter().any(|a| a == sub)),
        _ => true,
    }
}

/// Telemetry events by `(session, command)`, each list in time order.
type HookEvents = HashMap<(String, String), Vec<(u64, String)>>;

/// An event is recorded when a run ends, at most this long after its call.
const EVENT_WINDOW_SECS: u64 = 60;

/// The events that could be the record of this command, earliest first. Never one
/// from before the call, which would belong to an earlier command.
fn matching_events<'a>(
    events: &'a HookEvents,
    sessions: &[String],
    expected_cmd: &str,
    sub_cmd: &str,
    cwd: Option<&str>,
    call_ts: u64,
) -> Vec<(&'a (String, String), usize)> {
    let latest = call_ts.saturating_add(EVENT_WINDOW_SECS);
    let mut found = Vec::new();
    for session in sessions {
        let key = (session.clone(), expected_cmd.to_string());
        let Some((key, entries)) = events.get_key_value(&key) else {
            continue;
        };
        let first = entries.partition_point(|(t, _)| *t < call_ts);
        for (at, (t, identity)) in entries.iter().enumerate().skip(first) {
            if *t > latest {
                break;
            }
            if event_matches_sub_cmd(expected_cmd, identity, sub_cmd, cwd) {
                found.push((*t, key, at));
            }
        }
    }
    found.sort_by_key(|&(t, ..)| t);
    found.into_iter().map(|(_, key, at)| (key, at)).collect()
}

/// Give each item at most one event it wants, and each event to at most one item, so
/// that as many items as possible get one. Earlier items are served first and never
/// lose theirs, though it may be exchanged for another they want.
fn assign<E: Copy + Eq + Hash>(wants: &[Vec<E>]) -> Vec<bool> {
    let mut holder: HashMap<E, usize> = HashMap::new();
    let mut held: Vec<Option<E>> = vec![None; wants.len()];
    for start in 0..wants.len() {
        // Search for a free event, moving holders to others they want
        let mut reached: HashMap<E, usize> = HashMap::new();
        let mut queue = VecDeque::from([start]);
        'search: while let Some(item) = queue.pop_front() {
            for &event in &wants[item] {
                if reached.contains_key(&event) {
                    continue;
                }
                reached.insert(event, item);
                if let Some(&other) = holder.get(&event) {
                    queue.push_back(other);
                    continue;
                }
                let mut free = event;
                loop {
                    let taker = reached[&free];
                    holder.insert(free, taker);
                    match held[taker].replace(free) {
                        Some(given_up) => free = given_up,
                        None => break 'search,
                    }
                }
            }
        }
    }
    held.iter().map(Option::is_some).collect()
}

fn explicit_trm_telemetry_cmd(kind: ReadCmdKind, sub_cmd: &str) -> Option<&'static str> {
    match kind {
        ReadCmdKind::TrmRead => Some("read"),
        ReadCmdKind::TrmRg => Some("rg"),
        ReadCmdKind::TrmFs => Some("fs"),
        ReadCmdKind::TrmGit => Some("git"),
        ReadCmdKind::TrmBuild => {
            fn base(t: &str) -> &str {
                t.rsplit('/').next().unwrap_or(t)
            }
            let mut toks = sub_cmd.split_whitespace();
            let first = toks.next().map(base);
            let exec = if first == Some("trm") {
                toks.next().map(base)
            } else {
                first
            };
            match exec {
                Some("swift" | "swiftc") => Some("swift"),
                _ => Some("cargo"),
            }
        }
        _ => None,
    }
}

/// What a command counts as, if the hook rewrote it and left this telemetry.
fn hooked_form(kind: ReadCmdKind) -> Option<(&'static str, ReadCmdKind)> {
    Some(match kind {
        ReadCmdKind::Cat | ReadCmdKind::Head | ReadCmdKind::Tail | ReadCmdKind::SedRead => {
            ("read", ReadCmdKind::TrmRead)
        }
        ReadCmdKind::Rg | ReadCmdKind::Grep => ("rg", ReadCmdKind::TrmRg),
        ReadCmdKind::Ls | ReadCmdKind::Find => ("fs", ReadCmdKind::TrmFs),
        ReadCmdKind::Git => ("git", ReadCmdKind::TrmGit),
        ReadCmdKind::Swift => ("swift", ReadCmdKind::TrmBuild),
        ReadCmdKind::Cargo => ("cargo", ReadCmdKind::TrmBuild),
        _ => return None,
    })
}

/// The `(call, segment)` pairs the hook turned into `trm` runs. All calls take part,
/// counted or not, so that none is credited with another's event.
fn hooked_segments(calls: &[Call], events: &HookEvents) -> HashSet<(usize, usize)> {
    // (whether it needs the hook, when, which segment) and the events it could be
    let mut wanting = Vec::new();
    for (index, call) in calls.iter().enumerate() {
        let (true, Some(call_ts)) = (
            matches!(call.agent.as_str(), "agy" | "antigravity" | "claude"),
            call.ts,
        ) else {
            continue;
        };
        for (part, (kind, sub_cmd)) in classify_shell_command(&call.cmd).iter().enumerate() {
            // Explicit `trm` calls claim first, so one can never mask a nearby bypass
            let (needs_hook, expected_cmd) =
                if let Some(cmd) = explicit_trm_telemetry_cmd(*kind, sub_cmd) {
                    (false, cmd)
                } else if let Some((cmd, _)) = hooked_form(*kind)
                    // Both the full command and this segment must be rewritable
                    && crate::hook::rewrite_shell_command(&call.cmd).is_some()
                    && crate::hook::rewrite_shell_command(sub_cmd).is_some()
                {
                    (true, cmd)
                } else {
                    continue;
                };
            let found = matching_events(
                events,
                &call.sessions,
                expected_cmd,
                sub_cmd,
                call.cwd.as_deref(),
                call_ts,
            );
            if !found.is_empty() {
                wanting.push(((needs_hook, call_ts, index, part), found));
            }
        }
    }
    wanting.sort_by_key(|(order, _)| *order);
    let (order, wants): (Vec<_>, Vec<_>) = wanting.into_iter().unzip();
    order
        .into_iter()
        .zip(assign(&wants))
        .filter(|((needs_hook, ..), served)| *needs_hook && *served)
        .map(|((_, _, index, part), _)| (index, part))
        .collect()
}

/// A shell command an agent ran.
struct Call {
    agent: String,
    ts: Option<u64>,
    /// Whether `ts` is the row's own time, not that of a row before it
    timed: bool,
    /// Whether a file new enough for the report holds the call
    recent: bool,
    /// Whether the report counts it
    counted: bool,
    model: String,
    cmd: String,
    cwd: Option<String>,
    /// Every session whose transcript holds the call: telemetry may name any of them
    sessions: Vec<String>,
}

#[derive(Default)]
struct Calls {
    all: Vec<Call>,
    /// Where each call with an ID sits in `all`
    by_id: HashMap<String, usize>,
}

impl Calls {
    /// Count a call once. A repeat adds its session, and the earliest timed copy says
    /// when and where the call was made, whichever file is read first.
    fn add(&mut self, id: Option<String>, call: Call) {
        let Some(id) = id else {
            self.all.push(call);
            return;
        };
        let Some(&at) = self.by_id.get(&id) else {
            self.by_id.insert(id, self.all.len());
            self.all.push(call);
            return;
        };
        let known = &mut self.all[at];
        known.recent |= call.recent;
        for session in &call.sessions {
            if !known.sessions.contains(session) {
                known.sessions.push(session.clone());
            }
        }
        // A row's own time beats a borrowed one; then the earlier wins
        let better = call.ts.is_some_and(|ts| {
            known
                .ts
                .is_none_or(|old| (!call.timed, ts) < (!known.timed, old))
        });
        if better {
            known.ts = call.ts;
            known.timed = call.timed;
            known.model = call.model;
            known.cmd = call.cmd;
            known.cwd = call.cwd.or_else(|| known.cwd.take());
        } else if known.cwd.is_none() {
            known.cwd = call.cwd;
        }
    }
}

/// Scan a folder of transcripts, returning how many are new enough for the report.
fn scan_dir(
    agent: &str,
    dir: &Path,
    file_cutoff: Option<u64>,
    exclude_undated: bool,
    calls: &mut Calls,
) -> usize {
    // Claude copies calls between files: an older one may hold a call's first record
    let read_cutoff = file_cutoff.filter(|_| agent != "claude");
    let mut files = Vec::new();
    collect_jsonl_files(dir, read_cutoff, &mut files);
    let mut recent_files = 0;
    for file in &files {
        let recent = file_passes_cutoff(file, file_cutoff);
        recent_files += usize::from(recent);
        scan_file(agent, file, recent, exclude_undated, calls);
    }
    recent_files
}

fn scan_file(agent: &str, path: &Path, recent: bool, exclude_undated: bool, calls: &mut Calls) {
    let Ok(content) = fs::read_to_string(path) else {
        return;
    };

    let session_id = session_id_for_transcript(agent, path);
    let mut current_model = "unknown".to_string();
    let mut current_ts: Option<u64> = None;

    for line in content.lines() {
        if let Some(m) = extract_json_string_field(line, "\"model\"")
            && !m.is_empty()
        {
            current_model = m;
        }
        let mut timed = false;
        if let Some(ts_str) = extract_json_string_field(line, "\"timestamp\"")
            .or_else(|| extract_json_string_field(line, "\"created_at\""))
        {
            if let Some(secs) = parse_iso8601_utc(&ts_str) {
                current_ts = Some(secs);
                timed = true;
            } else if exclude_undated {
                current_ts = None;
            }
        }

        // Only Claude's calls are read with their IDs
        let anonymous = |cmds: Vec<String>| cmds.into_iter().map(|cmd| (None, cmd)).collect();
        let cmds: Vec<(Option<String>, String)> = match agent {
            "agy" | "antigravity" => anonymous(extract_antigravity_cmds(line)),
            "codex" => anonymous(extract_codex_cmds(line)),
            "claude" => extract_claude_cmds(line),
            "copilot" => anonymous(extract_copilot_cmds(line)),
            "pi" => anonymous(extract_pi_cmds(line)),
            _ => Vec::new(),
        };

        // Claude records the working folder on each line; other agents do not
        let cwd = (agent == "claude")
            .then(|| extract_json_string_field(line, "\"cwd\""))
            .flatten();
        for (id, cmd) in cmds {
            let call = Call {
                agent: agent.to_string(),
                ts: current_ts,
                timed,
                recent,
                counted: false,
                model: current_model.clone(),
                cmd,
                cwd: cwd.clone(),
                sessions: session_id.clone().into_iter().collect(),
            };
            calls.add(id, call);
        }
    }
}

fn count_calls(
    calls: &[Call],
    hook_events: &HookEvents,
    by_agent: &mut BTreeMap<String, AuditBucket>,
    by_model: &mut BTreeMap<String, AuditBucket>,
    samples: &mut Vec<BypassSample>,
    runner_candidates: &mut BTreeMap<&'static str, usize>,
) {
    let hooked = hooked_segments(calls, hook_events);
    for (index, call) in calls.iter().enumerate() {
        if !call.counted {
            continue;
        }
        let (agent, current_ts) = (call.agent.as_str(), call.ts);
        let current_model = call.model.as_str();
        for (part, (raw_kind, sub_cmd)) in classify_shell_command(&call.cmd).into_iter().enumerate()
        {
            let kind = match hooked_form(raw_kind) {
                Some((_, promoted)) if hooked.contains(&(index, part)) => promoted,
                _ => raw_kind,
            };
            if let ReadCmdKind::Runner(name) = kind {
                *runner_candidates.entry(name).or_default() += 1;
                continue;
            }
            let ab = by_agent.entry(agent.to_string()).or_default();
            let mb = by_model
                .entry(format!("{agent}/{current_model}"))
                .or_default();
            match kind {
                ReadCmdKind::Runner(_) => unreachable!(),
                ReadCmdKind::TrmRead => {
                    ab.trm_read += 1;
                    mb.trm_read += 1;
                }
                ReadCmdKind::Cat => {
                    ab.cat += 1;
                    mb.cat += 1;
                    record_sample(samples, current_ts, agent, current_model, "cat", sub_cmd);
                }
                ReadCmdKind::Head => {
                    ab.head += 1;
                    mb.head += 1;
                    record_sample(samples, current_ts, agent, current_model, "head", sub_cmd);
                }
                ReadCmdKind::Tail => {
                    ab.tail += 1;
                    mb.tail += 1;
                    record_sample(samples, current_ts, agent, current_model, "tail", sub_cmd);
                }
                ReadCmdKind::SedRead => {
                    ab.sed_read += 1;
                    mb.sed_read += 1;
                    record_sample(samples, current_ts, agent, current_model, "sed -n", sub_cmd);
                }
                ReadCmdKind::TrmRg => {
                    ab.trm_rg += 1;
                    mb.trm_rg += 1;
                }
                ReadCmdKind::Rg => {
                    ab.rg += 1;
                    mb.rg += 1;
                    record_sample(samples, current_ts, agent, current_model, "rg", sub_cmd);
                }
                ReadCmdKind::Grep => {
                    ab.grep += 1;
                    mb.grep += 1;
                    record_sample(samples, current_ts, agent, current_model, "grep", sub_cmd);
                }
                ReadCmdKind::TrmBuild => {
                    ab.trm_build += 1;
                    mb.trm_build += 1;
                }
                ReadCmdKind::Swift => {
                    ab.swift += 1;
                    mb.swift += 1;
                    record_sample(samples, current_ts, agent, current_model, "swift", sub_cmd);
                }
                ReadCmdKind::Cargo => {
                    ab.cargo += 1;
                    mb.cargo += 1;
                    record_sample(samples, current_ts, agent, current_model, "cargo", sub_cmd);
                }
                ReadCmdKind::TrmGit => {
                    ab.trm_git += 1;
                    mb.trm_git += 1;
                }
                ReadCmdKind::Git => {
                    ab.git += 1;
                    mb.git += 1;
                    record_sample(samples, current_ts, agent, current_model, "git", sub_cmd);
                }
                ReadCmdKind::TrmFs => {
                    ab.trm_fs += 1;
                    mb.trm_fs += 1;
                }
                ReadCmdKind::Ls => {
                    ab.ls += 1;
                    mb.ls += 1;
                    record_sample(samples, current_ts, agent, current_model, "ls", sub_cmd);
                }
                ReadCmdKind::Find => {
                    ab.find += 1;
                    mb.find += 1;
                    record_sample(samples, current_ts, agent, current_model, "find", sub_cmd);
                }
            }
        }
    }
}

fn record_sample(
    samples: &mut Vec<BypassSample>,
    ts: Option<u64>,
    agent: &str,
    model: &str,
    kind: &'static str,
    cmd: String,
) {
    samples.push(BypassSample {
        ts,
        agent: agent.to_string(),
        model: model.to_string(),
        kind,
        cmd,
    });
}

fn extract_antigravity_cmds(line: &str) -> Vec<String> {
    if !line.contains("\"run_command\"") {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(idx) = line[pos..].find("\"CommandLine\"") {
        let abs = pos + idx + "\"CommandLine\"".len();
        if let Some((val, next_pos)) = parse_json_value_after_colon(line, abs) {
            // Antigravity sometimes double-quotes the string inside CommandLine
            let unquoted = val
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(&val)
                .to_string();
            out.push(unquoted);
            pos = next_pos;
        } else {
            break;
        }
    }
    out
}

fn extract_codex_cmds(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    // 1. custom_tool_call with JS exec wrapper: tools.exec_command({cmd:"..."})
    if line.contains("\"custom_tool_call\"") && line.contains("exec_command") {
        if let Some(input) = extract_json_string_field(line, "\"input\"") {
            extract_js_cmd_literals(&input, &mut out);
        }
        return out;
    }
    // 2. function_call with exec_command / shell_command / shell
    if line.contains("\"function_call\"")
        && (line.contains("\"exec_command\"")
            || line.contains("\"shell_command\"")
            || line.contains("\"shell\""))
        && let Some(args_str) = extract_json_string_field(line, "\"arguments\"")
        && let Some(cmd) = extract_json_string_field(&args_str, "\"cmd\"")
            .or_else(|| extract_json_string_field(&args_str, "\"command\""))
    {
        out.push(cmd);
    }
    out
}

fn extract_js_cmd_literals(js: &str, out: &mut Vec<String>) {
    let mut pos = 0;
    while let Some(idx) = js[pos..].find("cmd:") {
        let mut i = pos + idx + 4;
        let bytes = js.as_bytes();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let quote = bytes[i];
        if (quote == b'"' || quote == b'\'' || quote == b'`')
            && let Some((s, next_i)) = parse_quoted_str(js, i, quote)
        {
            out.push(s);
            pos = next_i;
            continue;
        }
        pos = i + 1;
    }
}

/// The Bash commands on one transcript row with their call IDs. Claude stores a call
/// again in `api-request-blob` rows, and a resumed session copies rows.
fn extract_claude_cmds(line: &str) -> Vec<(Option<String>, String)> {
    if !line.contains("\"Bash\"") || !line.contains("\"tool_use\"") {
        return Vec::new();
    }
    let row = JsonParser::parse(line).ok();
    let calls: Vec<_> = row
        .as_ref()
        .and_then(|row| row.get("message")?.get("content")?.as_array())
        .into_iter()
        .flatten()
        .filter(|item| {
            let is = |key, value| item.get(key).and_then(|v| v.as_str()) == Some(value);
            is("type", "tool_use") && is("name", "Bash")
        })
        .collect();
    // A row of another shape has no ids to tell calls apart
    if calls.is_empty() {
        return extract_all_command_fields(line)
            .into_iter()
            .map(|cmd| (None, cmd))
            .collect();
    }
    calls
        .into_iter()
        .filter_map(|call| {
            let cmd = call.get("input")?.get("command")?.as_str()?;
            let id = call.get("id").and_then(|v| v.as_str());
            Some((id.map(str::to_string), cmd.to_string()))
        })
        .collect()
}

fn extract_copilot_cmds(line: &str) -> Vec<String> {
    if !line.contains("\"tool.execution_start\"") {
        return Vec::new();
    }
    if !(line.contains("\"toolName\":\"bash\"")
        || line.contains("\"toolName\":\"shell\"")
        || line.contains("\"toolName\":\"powershell\""))
    {
        return Vec::new();
    }
    extract_all_command_fields(line)
}

fn extract_pi_cmds(line: &str) -> Vec<String> {
    if !line.contains("\"toolCall\"") || !line.contains("\"bash\"") {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(idx) = line[pos..].find("\"type\":\"toolCall\"") {
        let start = pos + idx;
        // Find next `"name"` and verify it's `"bash"` before extracting `"command"`
        let window_end = (start + 4096).min(line.len());
        let mut slice_end = window_end;
        while slice_end > start && !line.is_char_boundary(slice_end) {
            slice_end -= 1;
        }
        let slice = &line[start..slice_end];
        if slice.contains("\"name\":\"bash\"")
            && let Some(cmd_idx) = slice.find("\"command\"")
            && let Some((val, _)) =
                parse_json_value_after_colon(slice, cmd_idx + "\"command\"".len())
        {
            out.push(val);
        }
        pos = start + "\"type\":\"toolCall\"".len();
    }
    out
}

fn extract_all_command_fields(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(idx) = line[pos..].find("\"command\"") {
        let abs = pos + idx + "\"command\"".len();
        if let Some((val, next_pos)) = parse_json_value_after_colon(line, abs) {
            out.push(val);
            pos = next_pos;
        } else {
            break;
        }
    }
    out
}

/// Split a shell command line into segments and classify file-reading commands.
/// Distinguishes file reads (`cat foo.rs`, `head -n 50 foo.rs`, `sed -n '1,50p' foo.rs`)
/// from piped filters (`rg foo | head -n 10`), heredoc writes (`cat <<EOF > f`), and edits (`sed -i`).
fn classify_shell_command(cmd: &str) -> Vec<(ReadCmdKind, String)> {
    let mut results = Vec::new();
    // Split on top-level `&&`, `||`, `;`, `\n` (keeping pipelines intact so we know what's piped!)
    for stmt in split_shell_statements(cmd) {
        // Only inspect the FIRST command of each pipeline (piped `| head` / `| tail` / `| sed`
        // is filtering stdout of a previous command, not reading a file!).
        let first_in_pipe = split_first_pipe(&stmt);
        let trimmed = first_in_pipe.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(kind) = classify_single_command(trimmed) {
            results.push((kind, trimmed.to_string()));
        }
    }
    results
}

fn classify_single_command(cmd: &str) -> Option<ReadCmdKind> {
    let tokens: Vec<&str> = cmd.split_whitespace().collect();
    if tokens.is_empty() {
        return None;
    }

    // Skip leading env assignments (`FOO=bar`), `env`, `command`, `time`
    let mut idx = 0;
    while idx < tokens.len() {
        let t = tokens[idx];
        if (t.contains('=') && !t.starts_with('-')) || t == "env" || t == "command" || t == "time" {
            idx += 1;
            continue;
        }
        break;
    }
    if idx >= tokens.len() {
        return None;
    }

    let bin = Path::new(tokens[idx])
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(tokens[idx]);
    let rest = &tokens[idx + 1..];

    match bin {
        "trm" | "strm" => match rest.first().copied() {
            Some("read") | Some("cat") | Some("head") | Some("tail") | Some("sed") => {
                Some(ReadCmdKind::TrmRead)
            }
            Some("rg") | Some("grep") => Some(ReadCmdKind::TrmRg),
            Some("ls") | Some("find") => Some(ReadCmdKind::TrmFs),
            Some("swift") | Some("swiftc") | Some("cargo") => Some(ReadCmdKind::TrmBuild),
            Some("git") => Some(ReadCmdKind::TrmGit),
            _ => None,
        },
        "pytest" => Some(ReadCmdKind::Runner("pytest")),
        "python" | "python3" if rest.starts_with(&["-m", "pytest"]) => {
            Some(ReadCmdKind::Runner("pytest"))
        }
        "go" if rest.starts_with(&["test"]) => Some(ReadCmdKind::Runner("go test")),
        "jest" => Some(ReadCmdKind::Runner("jest")),
        "vitest" => Some(ReadCmdKind::Runner("vitest")),
        "npx" if rest.starts_with(&["jest"]) => Some(ReadCmdKind::Runner("jest")),
        "npx" if rest.starts_with(&["vitest"]) => Some(ReadCmdKind::Runner("vitest")),
        "npm" if rest.starts_with(&["test"]) || rest.starts_with(&["run", "test"]) => {
            Some(ReadCmdKind::Runner("npm test"))
        }
        "phpunit" => Some(ReadCmdKind::Runner("phpunit")),
        "pest" => Some(ReadCmdKind::Runner("pest")),
        "ls" => Some(ReadCmdKind::Ls),
        "find" => {
            // Ignore mutating find invocations (`-delete`, `-exec`, `-execdir`)
            let mutating = rest
                .iter()
                .any(|t| matches!(*t, "-delete" | "-exec" | "-execdir" | "-ok"));
            if mutating {
                None
            } else {
                Some(ReadCmdKind::Find)
            }
        }
        "git" => match rest.first().copied() {
            Some("status") => {
                let already_compact = rest[1..]
                    .iter()
                    .any(|a| *a == "-s" || *a == "--short" || a.starts_with("--porcelain"));
                if already_compact {
                    None
                } else {
                    Some(ReadCmdKind::Git)
                }
            }
            Some("log") => {
                let already_compact = rest[1..].iter().any(|a| {
                    *a == "--oneline" || a.starts_with("--format") || a.starts_with("--pretty")
                });
                if already_compact {
                    None
                } else {
                    Some(ReadCmdKind::Git)
                }
            }
            Some("diff") => {
                let already_compact = rest[1..].iter().any(|a| {
                    matches!(
                        *a,
                        "--stat" | "--shortstat" | "--numstat" | "--name-only" | "--name-status"
                    )
                });
                if already_compact {
                    None
                } else {
                    Some(ReadCmdKind::Git)
                }
            }
            _ => None,
        },
        "swift" => match rest.first().copied() {
            Some("build") | Some("test") => Some(ReadCmdKind::Swift),
            _ => None,
        },
        "swiftc" => Some(ReadCmdKind::Swift),
        "cargo" => match rest.first().copied() {
            Some("build") | Some("test") | Some("check") | Some("clippy") | Some("b")
            | Some("c") => Some(ReadCmdKind::Cargo),
            _ => None,
        },
        "rg" => Some(ReadCmdKind::Rg),
        "grep" | "egrep" | "fgrep" => {
            if !rest.is_empty() {
                Some(ReadCmdKind::Grep)
            } else {
                None
            }
        }
        "cat" => {
            // Ignore heredoc / redirection writes like `cat <<EOF > file`
            if rest
                .iter()
                .any(|t| t.starts_with("<<") || *t == ">" || *t == ">>")
            {
                return None;
            }
            // Must have at least one non-flag file argument
            if rest.iter().any(|t| !t.starts_with('-')) {
                Some(ReadCmdKind::Cat)
            } else {
                None
            }
        }
        "head" => {
            if has_file_arg_for_head_tail(rest) {
                Some(ReadCmdKind::Head)
            } else {
                None
            }
        }
        "tail" => {
            if has_file_arg_for_head_tail(rest) {
                Some(ReadCmdKind::Tail)
            } else {
                None
            }
        }
        "sed" => {
            // Only count `sed -n ...` file reading (not `sed -i` edits)
            let has_n = rest
                .iter()
                .any(|t| *t == "-n" || *t == "--quiet" || *t == "--silent");
            let has_i = rest.iter().any(|t| t.starts_with("-i"));
            if has_n && !has_i && rest.len() >= 3 {
                Some(ReadCmdKind::SedRead)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn has_file_arg_for_head_tail(rest: &[&str]) -> bool {
    let mut i = 0;
    while i < rest.len() {
        let t = rest[i];
        if t == "-n" || t == "-c" {
            i += 2;
            continue;
        }
        if t.starts_with('-') {
            i += 1;
            continue;
        }
        return true;
    }
    false
}

fn split_shell_statements(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let bytes = cmd.as_bytes();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            let ch = cmd[i..].chars().next().unwrap();
            cur.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if in_double {
            if b == b'\\' && i + 1 < bytes.len() {
                let ch = cmd[i + 1..].chars().next().unwrap();
                cur.push('\\');
                cur.push(ch);
                i += 1 + ch.len_utf8();
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
            let ch = cmd[i..].chars().next().unwrap();
            cur.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if b == b'\'' {
            in_single = true;
            cur.push('\'');
            i += 1;
            continue;
        }
        if b == b'"' {
            in_double = true;
            cur.push('"');
            i += 1;
            continue;
        }
        if b == b';' || b == b'\n' {
            if !cur.trim().is_empty() {
                out.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
            i += 1;
            continue;
        }
        if i + 1 < bytes.len()
            && ((b == b'&' && bytes[i + 1] == b'&') || (b == b'|' && bytes[i + 1] == b'|'))
        {
            if !cur.trim().is_empty() {
                out.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
            i += 2;
            continue;
        }
        let ch = cmd[i..].chars().next().unwrap();
        cur.push(ch);
        i += ch.len_utf8();
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

fn split_first_pipe(stmt: &str) -> &str {
    let bytes = stmt.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        if b == b'\'' {
            in_single = true;
        } else if b == b'"' {
            in_double = true;
        } else if b == b'|' {
            return &stmt[..i];
        }
        i += 1;
    }
    stmt
}

fn extract_json_string_field(line: &str, key_quoted: &str) -> Option<String> {
    let idx = line.find(key_quoted)?;
    let (val, _) = parse_json_value_after_colon(line, idx + key_quoted.len())?;
    Some(val)
}

fn parse_json_value_after_colon(s: &str, mut i: usize) -> Option<(String, usize)> {
    let bytes = s.as_bytes();
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if bytes.get(i) != Some(&b':') {
        return None;
    }
    i += 1;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if bytes.get(i) != Some(&b'"') {
        return None;
    }
    parse_quoted_str(s, i, b'"')
}

fn parse_quoted_str(s: &str, start: usize, quote: u8) -> Option<(String, usize)> {
    let bytes = s.as_bytes();
    if bytes.get(start) != Some(&quote) {
        return None;
    }
    let mut i = start + 1;
    let mut out = String::new();
    while i < bytes.len() {
        let b = bytes[i];
        if b == quote {
            return Some((out, i + 1));
        }
        if b == b'\\' {
            i += 1;
            if i >= bytes.len() {
                return None;
            }
            match bytes[i] {
                b'"' => out.push('"'),
                b'\'' => out.push('\''),
                b'`' => out.push('`'),
                b'\\' => out.push('\\'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'u' if i + 4 < bytes.len() => {
                    let hex = &s[i + 1..i + 5];
                    if let Ok(code) = u32::from_str_radix(hex, 16)
                        && let Some(ch) = char::from_u32(code)
                    {
                        out.push(ch);
                    }
                    i += 4;
                }
                other => out.push(other as char),
            }
            i += 1;
            continue;
        }
        let ch = s[i..].chars().next()?;
        out.push(ch);
        i += ch.len_utf8();
    }
    None
}

/// Parse a transcript timestamp to whole Unix seconds, assuming UTC if no offset is present.
pub(crate) fn parse_iso8601_utc(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() < 19
        || !s.is_ascii()
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let fields = [
        &s[0..4],
        &s[5..7],
        &s[8..10],
        &s[11..13],
        &s[14..16],
        &s[17..19],
    ];
    if fields
        .iter()
        .any(|field| !field.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let year: i64 = s[0..4].parse().ok()?;
    let month: u32 = s[5..7].parse().ok()?;
    let day: u32 = s[8..10].parse().ok()?;
    let hour: u64 = s[11..13].parse().ok()?;
    let min: u64 = s[14..16].parse().ok()?;
    let sec: u64 = s[17..19].parse().ok()?;
    let days_in_month = match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return None,
    };
    if !(1..=days_in_month).contains(&day) || hour > 23 || min > 59 || sec > 59 {
        return None;
    }
    let mut zone = &s[19..];
    if let Some(fraction) = zone.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        zone = &fraction[digits..];
    }
    let offset = match zone.as_bytes() {
        b"" | b"Z" => 0,
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2]
            if [h1, h2, m1, m2].iter().all(|b| b.is_ascii_digit()) =>
        {
            let hours: i64 = zone[1..3].parse().ok()?;
            let minutes: i64 = zone[4..6].parse().ok()?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            let seconds = hours * 3_600 + minutes * 60;
            if *sign == b'-' { -seconds } else { seconds }
        }
        _ => return None,
    };
    // Howard Hinnant's days-from-civil algorithm (days since 1970-01-01)
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + (doe as i64) - 719_468;
    u64::try_from(days * 86_400 + (hour * 3_600 + min * 60 + sec) as i64 - offset).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn promotes_hook_rewritten_bypasses_when_telemetry_matches() {
        let events: HookEvents = HashMap::from([
            (
                ("sess-1".into(), "cargo".into()),
                vec![(1_005, "cargo:test".into())],
            ),
            (("sess-1".into(), "rg".into()), vec![(1_005, "rg".into())]),
        ]);
        let call = |cmd: &str, session: &str, ts: u64| Call {
            agent: "agy".into(),
            ts: Some(ts),
            timed: true,
            recent: true,
            counted: true,
            model: "unknown".into(),
            cmd: cmd.into(),
            cwd: None,
            sessions: vec![session.into()],
        };
        let calls = [
            // Pre-hook command with a matching `trm cargo` event: credited
            call("cargo test --offline", "sess-1", 1_000),
            // The event is already taken
            call("cargo test --offline", "sess-1", 1_002),
            // `egrep` is never rewritten, and a search needs its working folder
            call("egrep token src && rg token src", "sess-1", 1_000),
            // The event belongs to another session
            call("cargo test --offline", "other-sess", 1_000),
        ];
        assert_eq!(hooked_segments(&calls, &events), HashSet::from([(0, 0)]));

        // Never matched backwards into a later command, nor after the window
        for ts in [1_006, 944] {
            let late = [call("cargo test", "sess-1", ts)];
            assert!(hooked_segments(&late, &events).is_empty(), "{ts}");
        }

        // Executable-token classification: `trm cargo test swift_fixture` is cargo, not swift
        assert_eq!(
            explicit_trm_telemetry_cmd(ReadCmdKind::TrmBuild, "trm cargo test swift_fixture"),
            Some("cargo")
        );
        assert_eq!(
            explicit_trm_telemetry_cmd(ReadCmdKind::TrmBuild, "trm swift test"),
            Some("swift")
        );
    }

    #[test]
    fn assignment_serves_as_many_as_it_can_and_earlier_ones_first() {
        // The first would take what only the second can use, and moves over
        assert_eq!(assign(&[vec![1, 2], vec![1]]), [true, true]);
        // A chain of three such moves
        assert_eq!(
            assign(&[vec![1, 2], vec![2, 3], vec![3, 4], vec![1]]),
            [true; 4]
        );
        // Too few events: the earlier ones keep theirs
        assert_eq!(assign(&[vec![1], vec![1], vec![1, 2]]), [true, false, true]);
        assert_eq!(assign::<u8>(&[vec![], vec![]]), [false, false]);
    }
}
