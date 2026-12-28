use std::collections::HashSet;
use std::io::{self, Read};

use crate::cli::PipeOptions;
use crate::json::{JsonParser, JsonValue};
use crate::telemetry;

pub fn run(opts: &PipeOptions) -> Result<(), String> {
    let mut stdin = io::stdin().lock();
    // Enough to recognize binary input before printing anything
    let mut raw_bytes_vec = Vec::new();
    (&mut stdin)
        .take(8192)
        .read_to_end(&mut raw_bytes_vec)
        .map_err(read_failed)?;
    if raw_bytes_vec.is_empty() {
        return Ok(());
    }
    let is_binary = raw_bytes_vec.contains(&0);

    // Nothing to change: copy it through as it arrives, so memory does not grow with it.
    // Binary input is only counted, whatever trimming was asked for
    if opts.raw || opts.all || is_binary || (!opts.summary && !opts.logs) {
        return pass_through(opts, &raw_bytes_vec, stdin, is_binary);
    }
    stdin.read_to_end(&mut raw_bytes_vec).map_err(read_failed)?;
    let raw_bytes = raw_bytes_vec.len();

    let total_lines = lines(&raw_bytes_vec).len().max(1);

    let (rendered, kind, eff_mode) = trim_piped(&raw_bytes_vec, opts);
    let (out_bytes, final_mode) = if rendered.len() >= raw_bytes {
        crate::output::write(&raw_bytes_vec)?;
        (raw_bytes, "raw")
    } else {
        crate::output::write(&rendered)?;
        (rendered.len(), eff_mode)
    };

    if opts.log_stats {
        telemetry::CommandEvent {
            cmd: "pipe",
            path: &format!("pipe:{kind}"),
            fp: None,
            location: None,
            lang: kind,
            req_mode: "auto",
            eff_mode: final_mode,
            total_lines,
            raw_bytes,
            out_bytes,
        }
        .log();
    }

    Ok(())
}

fn read_failed(e: io::Error) -> String {
    format!("failed to read stdin: {e}")
}

/// Print stdin unchanged, or only say it is binary when no full output was asked for.
fn pass_through(
    opts: &PipeOptions,
    head: &[u8],
    mut rest: impl Read,
    is_binary: bool,
) -> Result<(), String> {
    let full = opts.raw || opts.all;
    let kind = if is_binary {
        "binary"
    } else if head.trim_ascii_start().starts_with(b"{") || head.trim_ascii_start().starts_with(b"[")
    {
        "json"
    } else {
        "text"
    };
    let (mut raw_bytes, mut newlines, mut last) = (0usize, 0usize, b'\n');
    let mut buf = vec![0u8; 64 * 1024];
    let mut chunk = head;
    loop {
        raw_bytes += chunk.len();
        newlines += chunk.iter().filter(|&&b| b == b'\n').count();
        last = chunk.last().copied().unwrap_or(last);
        if full || !is_binary {
            crate::output::write(chunk)?;
        }
        let n = loop {
            match rest.read(&mut buf) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                result => break result.map_err(read_failed)?,
            }
        };
        if n == 0 {
            break;
        }
        chunk = &buf[..n];
    }
    if !full && is_binary {
        let msg = format!("[trm: binary stdin ({raw_bytes} B) — skipped]\n");
        return crate::output::write(msg.as_bytes());
    }
    if opts.log_stats {
        // As `str::lines` counts them for text: a last line without a newline counts too
        let total_lines = if full {
            newlines
        } else {
            newlines + usize::from(last != b'\n')
        };
        telemetry::CommandEvent {
            cmd: "pipe",
            path: &format!("pipe:{kind}"),
            fp: None,
            location: None,
            lang: kind,
            req_mode: if opts.raw {
                "raw"
            } else if opts.all {
                "all"
            } else {
                "auto"
            },
            eff_mode: "raw",
            total_lines: total_lines.max(1),
            raw_bytes,
            out_bytes: raw_bytes,
        }
        .log();
    }
    Ok(())
}

/// The lines as `str::lines` gives them, but as bytes: read as text, lines that differ only
/// in bytes that are not UTF-8 would look the same.
fn lines(raw: &[u8]) -> Vec<&[u8]> {
    let without_end = |line| match <[u8]>::strip_suffix(line, b"\n") {
        Some(line) => line.strip_suffix(b"\r").unwrap_or(line),
        None => line,
    };
    raw.split_inclusive(|&b| b == b'\n')
        .map(without_end)
        .collect()
}

fn trim_piped(raw: &[u8], opts: &PipeOptions) -> (Vec<u8>, &'static str, &'static str) {
    let lines = lines(raw);
    if let Ok(text) = std::str::from_utf8(raw)
        && text.trim_start().starts_with(['{', '['])
        && let Ok(val) = JsonParser::parse(text.trim())
    {
        // A sample cannot say whether a row it leaves out is the one that matters
        if opts.summary && (raw.len() > 2048 || lines.len() > 40) {
            let summary = summarize_json_root(&val, raw.len());
            return (summary.into_bytes(), "json", "summary");
        }
        return (raw.to_vec(), "json", "raw");
    }

    // A preview cannot say whether a row it leaves out is the one that matters
    if opts.summary
        && let Some(table) = try_trim_table(&lines)
    {
        return (table, "sql", "trimmed");
    }
    // Plain text, CSV and logs can look identical, so only a request changes them
    if !opts.logs {
        return (raw.to_vec(), "text", "raw");
    }

    let log_trimmed = trim_logs(&lines, opts);
    if log_trimmed.len() < raw.len() {
        (log_trimmed, "text", "trimmed")
    } else {
        (raw.to_vec(), "text", "raw")
    }
}

fn summarize_json_root(val: &JsonValue, raw_bytes: usize) -> String {
    let mut out = String::new();
    match val {
        JsonValue::Array(items) => {
            out.push_str(&format!(
                "array[{} items] (a sample, first {} shown):\n",
                items.len(),
                items.len().min(2)
            ));
            for (idx, item) in items.iter().take(2).enumerate() {
                out.push_str(&format!("  [{idx}] {}\n", format_json_brief(item, 0)));
            }
            if items.len() > 2 {
                out.push_str(&format!("  ... (+{} more items)\n", items.len() - 2));
            }
        }
        JsonValue::Object(entries) => {
            out.push_str(&format!(
                "object ({} keys; values are samples):\n",
                entries.len()
            ));
            for (k, v) in entries.iter().take(24) {
                out.push_str(&format!("  \"{k}\": {}\n", format_json_brief(v, 1)));
            }
            if entries.len() > 24 {
                out.push_str(&format!("  ... (+{} more keys)\n", entries.len() - 24));
            }
        }
        _ => out.push_str(&format!("{}\n", format_json_brief(val, 0))),
    }
    out.push_str(&format!(
        "[trm: json summary of {raw_bytes} B: a sample, not every row — run without --summary or with --raw for the full JSON]\n"
    ));
    out
}

fn format_json_brief(val: &JsonValue, depth: usize) -> String {
    match val {
        JsonValue::Null => "null".into(),
        JsonValue::Bool(b) => b.to_string(),
        JsonValue::Num(_) | JsonValue::Exact(_) => val.to_compact_string(),
        JsonValue::Str(s) => {
            if s.chars().count() > 60 {
                let end = s.char_indices().nth(57).map_or(s.len(), |(i, _)| i);
                format!("\"{}…\"", &s[..end])
            } else {
                format!("\"{s}\"")
            }
        }
        JsonValue::Array(items) => {
            if depth >= 2 || items.is_empty() {
                format!("[{} items]", items.len())
            } else {
                let first = format_json_brief(&items[0], depth + 1);
                format!("[{} items, sample: {first}]", items.len())
            }
        }
        JsonValue::Object(entries) => {
            if depth >= 2 || entries.is_empty() {
                format!("{{{} keys}}", entries.len())
            } else {
                let preview: Vec<String> = entries
                    .iter()
                    .take(5)
                    .map(|(k, v)| format!("{k}: {}", format_json_brief(v, depth + 1)))
                    .collect();
                let more = if entries.len() > 5 {
                    format!(", +{} more", entries.len() - 5)
                } else {
                    String::new()
                };
                format!("{{{}{more}}}", preview.join(", "))
            }
        }
    }
}

/// A preview of one MySQL-style box table: its header, 13 intact rows, a count of
/// the others and any footer. Any other shape is left to be shown whole.
fn try_trim_table(lines: &[&[u8]]) -> Option<Vec<u8>> {
    let border = |l: &[u8]| {
        l.starts_with(b"+") && l.windows(3).any(|part| part == b"---") && l.ends_with(b"+")
    };
    let row = |l: &[u8]| l.starts_with(b"|") && l.ends_with(b"|");
    if lines.len() < 4 || !(border(lines[0]) && row(lines[1]) && border(lines[2])) {
        return None;
    }
    let end = 3 + lines[3..].iter().position(|l| !row(l))?;
    let (data, rest) = (&lines[3..end], &lines[end..]);
    let footer_is_text = rest[1..].iter().all(|l| !row(l) && !border(l));
    if data.len() <= 15 || !border(rest[0]) || !footer_is_text {
        return None;
    }
    let omitted = format!("| ... (+{} rows omitted) ... |", data.len() - 13);
    let summary = format!(
        "[trm: table of {} rows, a preview, not every row (13 shown) — run without --summary or with --raw for the full table]",
        data.len()
    );
    let mut out = lines[..3].to_vec();
    out.extend(&data[..10]);
    out.push(omitted.as_bytes());
    out.extend(&data[data.len() - 3..]);
    out.extend(rest);
    out.push(summary.as_bytes());
    Some(joined(&out))
}

/// The lines, each with its end.
fn joined(lines: &[impl AsRef<[u8]>]) -> Vec<u8> {
    let mut out = Vec::new();
    for line in lines {
        out.extend_from_slice(line.as_ref());
        out.push(b'\n');
    }
    out
}

/// How many distinct error and warning lines a cut keeps from the middle.
const MAX_MIDDLE_DIAGNOSTICS: usize = 25;

fn trim_logs(lines: &[&[u8]], opts: &PipeOptions) -> Vec<u8> {
    // Pass 1: merge identical neighbours only. A differing digit or timestamp is data
    let mut collapsed: Vec<(&[u8], usize, bool)> = Vec::new();

    for &raw_line in lines {
        let important = is_important_log_line(&String::from_utf8_lossy(raw_line));
        if !important
            && let Some(last) = collapsed.last_mut()
            && last.0 == raw_line
        {
            last.1 += 1;
            continue;
        }
        collapsed.push((raw_line, 1, important));
    }

    // (printed line, important, original lines it stands for)
    let formatted: Vec<(Vec<u8>, bool, usize)> = collapsed
        .into_iter()
        .map(|(line, cnt, imp)| {
            let mut line = line.to_vec();
            if cnt > 1 {
                line.extend(format!(" (x{cnt})").bytes());
            }
            (line, imp, cnt)
        })
        .collect();

    let cap = opts.max_lines.unwrap_or(120);
    if formatted.len() <= cap {
        let changed = formatted.len() < lines.len();
        let mut out: Vec<Vec<u8>> = formatted.into_iter().map(|(l, _, _)| l).collect();
        if changed {
            out.push(
                format!(
                    "[trm: collapsed duplicate lines ({} lines total) — use --raw for full]",
                    lines.len()
                )
                .into_bytes(),
            );
        }
        return joined(&out);
    }

    let head = cap / 2;
    let tail = cap - head;
    let mid_end = formatted.len() - tail;
    let mut seen = HashSet::new();
    let mut diagnostics = Vec::new();
    let mut omitted = 0;
    // Keep FAIL evidence independently so it cannot displace existing diagnostics.
    // Start just before the cut in case the header is already in the head.
    let mut failures = HashSet::new();
    let mut keep_until = 0;
    for (i, (line, important, count)) in formatted[..mid_end]
        .iter()
        .enumerate()
        .skip(head.saturating_sub(2))
    {
        let text = String::from_utf8_lossy(line);
        if failures.len() < MAX_MIDDLE_DIAGNOSTICS
            && text
                .trim_start()
                .split([' ', '\t', ':'])
                .next()
                .is_some_and(|word| word.eq_ignore_ascii_case("fail"))
        {
            // Compare the entire block, even when its last lines fall in the tail.
            let context = formatted[i + 1..]
                .iter()
                .take(2)
                .take_while(|(line, _, _)| {
                    let text = String::from_utf8_lossy(line);
                    text.trim_start().split_once(':').is_some_and(|(key, _)| {
                        key.eq_ignore_ascii_case("input") || key.eq_ignore_ascii_case("contract")
                    })
                })
                .count();
            let end = i + 1 + context;
            if i < head || failures.insert(&formatted[i..end]) {
                keep_until = end;
            }
        }
        if i < head {
            continue;
        }
        let diagnostic = *important && seen.insert(line) && seen.len() <= MAX_MIDDLE_DIAGNOSTICS;
        if diagnostic || i < keep_until {
            diagnostics.push(line.clone());
        } else {
            omitted += count;
        }
    }

    let mut out: Vec<Vec<u8>> = formatted[..head].iter().map(|f| f.0.clone()).collect();
    let shown = diagnostics.len();
    let notice = if diagnostics.is_empty() {
        format!("... ({omitted} lines omitted) ...")
    } else if shown > seen.len().min(MAX_MIDDLE_DIAGNOSTICS) {
        format!(
            "... ({omitted} lines omitted; showing {shown} diagnostic and context lines — use --raw for all) ..."
        )
    } else {
        format!(
            "... ({omitted} lines omitted; showing {shown} of {} distinct error/warn lines — use --raw for all) ...",
            seen.len()
        )
    };
    out.push(notice.into_bytes());
    out.extend(diagnostics);
    out.extend(formatted[mid_end..].iter().map(|f| f.0.clone()));
    let summary = format!(
        "[trm: piped log ({} lines, {omitted} omitted) — use --raw or --all for full]",
        lines.len()
    );
    out.push(summary.into_bytes());
    joined(&out)
}

fn is_important_log_line(line: &str) -> bool {
    let lower = line.to_lowercase();
    lower.contains("error")
        || lower.contains("warn")
        || lower.contains("fatal")
        || lower.contains("panic")
        || lower.contains("exception")
        || lower.contains("traceback")
        || lower.contains("failed")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trim_piped(raw: &str, opts: &PipeOptions) -> (String, &'static str, &'static str) {
        let (out, kind, mode) = super::trim_piped(raw.as_bytes(), opts);
        (String::from_utf8(out).unwrap(), kind, mode)
    }

    const SUMMARY: PipeOptions = PipeOptions {
        logs: false,
        summary: true,
        raw: false,
        all: false,
        max_lines: None,
        log_stats: true,
    };

    #[test]
    fn summarizes_large_json_array() {
        let items: Vec<String> = (0..80)
            .map(|i| {
                format!(r#"{{"id":{i},"name":"item_{i}","active":true,"payload":"abcdef123456"}}"#)
            })
            .collect();
        let json = format!("[{}]", items.join(","));
        let opts = PipeOptions {
            summary: true,
            ..PipeOptions::default()
        };
        // Only when asked for
        let (out, kind, mode) = trim_piped(&json, &PipeOptions::default());
        assert_eq!((out.as_str(), kind, mode), (json.as_str(), "json", "raw"));
        let (out, kind, mode) = trim_piped(&json, &opts);
        assert_eq!(kind, "json");
        assert_eq!(mode, "summary");
        assert!(out.contains("array[80 items]"));
        assert!(out.contains("[trm: json summary"));
        assert!(out.len() < json.len());
    }

    #[test]
    fn collapses_repeated_logs_and_preserves_errors() {
        let mut lines = Vec::new();
        for i in 0..160 {
            if i == 80 {
                lines.push("2026-11-27T10:00:00Z ERROR database connection refused".to_string());
            } else {
                lines.push("2026-11-27T10:00:00Z INFO heartbeat ok".to_string());
            }
        }
        let raw = lines.join("\n");
        let (out, kind, mode) = trim_piped(&raw, &logs());
        assert_eq!(kind, "text");
        assert_eq!(mode, "trimmed");
        assert!(out.contains("(x80)"));
        assert!(out.contains("ERROR database connection refused"));
        assert!(out.len() < raw.len());
    }

    /// Piped through with every byte intact.
    fn assert_untouched(raw: &str) {
        let (out, _, mode) = trim_piped(raw, &PipeOptions::default());
        assert_eq!(mode, "raw", "{out}");
        assert_eq!(out, raw);
    }

    #[test]
    fn lines_that_differ_only_in_digits_are_separate_records() {
        let payments: String = (0..40)
            .map(|i| {
                format!(
                    "2026-12-01 10:00:00 payment ok account {} amount {}\n",
                    1000 + i,
                    i * 977
                )
            })
            .collect();
        assert_untouched(&payments);
        let addresses: String = (1..=40)
            .map(|i| format!("10.0.0.{i} - - GET /admin 200\n"))
            .collect();
        assert_untouched(&addresses);
        // Only the timestamp differs: still not the same line
        let ticks: String = (0..40)
            .map(|i| format!("2026-12-01T10:00:{i:02}Z heartbeat\n"))
            .collect();
        assert_untouched(&ticks);
    }

    #[test]
    fn identical_consecutive_log_lines_still_collapse() {
        let raw = format!("start\n{}end\n", "retrying connection\n".repeat(30));
        let (out, _, mode) = trim_piped(&raw, &logs());
        assert_eq!(mode, "trimmed");
        assert!(
            out.starts_with("start\nretrying connection (x30)\nend\n"),
            "{out}"
        );
    }

    fn logs() -> PipeOptions {
        PipeOptions {
            logs: true,
            ..PipeOptions::default()
        }
    }

    #[test]
    fn text_that_could_be_data_is_untouched_unless_logs_are_requested() {
        assert_untouched(&format!("account\n{}", "alice\n".repeat(40)));
        assert_untouched(&format!("name,amount\n{}bob\n", "alice,5\n".repeat(30)));
        assert_untouched(&"retrying connection\n".repeat(200));
        let numbers: String = (0..300).map(|i| format!("{i}\n")).collect();
        assert_untouched(&numbers);
    }

    #[test]
    fn cut_logs_keep_fail_headers_and_only_adjacent_evidence() {
        let noise: String = (0..150)
            .map(|i| format!("INFO {i:03} fixture processed successfully\n"))
            .collect();
        let evidence =
            "FAIL retry-recovery: got 2, expected 0\ninput: a|bad\ncontract: count final states\n";
        let raw = format!("{noise}{evidence}{noise}");
        let (out, _, _) = trim_piped(&raw, &logs());
        assert!(out.contains(evidence), "{out}");
        assert!(out.contains("303 lines, 180 omitted"), "{out}");

        let errors: String = (0..25).map(|i| format!("ERROR {i}\n")).collect();
        let raw = format!("{noise}FAILOVER complete\ninput: unrelated\n{errors}{evidence}{noise}");
        let (out, _, _) = trim_piped(&raw, &logs());
        assert!(out.contains(&errors) && out.contains(evidence));
        assert!(!out.contains("FAILOVER") && !out.contains("unrelated"));

        let distinct: String = (0..26)
            .map(|i| format!("FAIL case {i}\ninput: a\ncontract: b\n"))
            .collect();
        let raw = format!("{noise}{distinct}{noise}");
        let (out, _, _) = trim_piped(&raw, &logs());
        assert_eq!(out.matches("FAIL case ").count(), 25);
        assert!(!out.contains("FAIL case 25"));
        assert!(out.contains("378 lines, 183 omitted"), "{out}");
    }

    #[test]
    fn repeated_failures_leave_room_for_distinct_headers_and_evidence() {
        let noise: String = (0..100).map(|i| format!("INFO record {i}\n")).collect();
        let repeated = "FAIL retry\ninput: failed\ncontract: expected\n";
        let distinct = "FAIL unique\ninput: failed\ncontract: expected\n\
                        FAIL retry\ninput: other\ncontract: expected\n\
                        FAIL retry\ninput: failed\ncontract: changed\n";
        let raw = format!("{noise}{}{distinct}{noise}", repeated.repeat(25));
        let (out, _, _) = trim_piped(&raw, &logs());
        assert_eq!(out.matches(repeated).count(), 1);
        assert!(out.contains(distinct), "{out}");
        assert!(out.contains("284 lines, 152 omitted"), "{out}");
    }

    #[test]
    fn fail_context_crosses_the_cut_but_stops_at_unrelated_lines() {
        let noise: String = (0..100).map(|i| format!("INFO record {i}\n")).collect();
        let raw = format!(
            "head\n  Fail: check\nInput: sample\nContract: exact\n{noise}FAIL\nother\ninput: unrelated\n{noise}"
        );
        let (out, _, _) = trim_piped(
            &raw,
            &PipeOptions {
                max_lines: Some(4),
                ..logs()
            },
        );
        assert!(out.contains("  Fail: check\n"));
        assert!(out.contains("Input: sample\nContract: exact\nFAIL\n"));
        assert!(!out.contains("unrelated"));
        assert!(out.contains("207 lines, 200 omitted"), "{out}");
    }

    #[test]
    fn cut_log_notices_account_for_every_original_line() {
        let numbered = |prefix: &str, n: usize| -> String {
            (0..n).map(|i| format!("{prefix} {i}\n")).collect()
        };
        let around =
            |middle: &str| format!("{}{middle}{}", numbered("head", 80), numbered("tail", 80));
        for (middle, errors_shown, notice) in [
            (
                numbered("ERROR", 40),
                25,
                "showing 25 of 40 distinct error/warn lines",
            ),
            (
                numbered("ERROR", 3),
                3,
                "showing 3 of 3 distinct error/warn lines",
            ),
            // Identical errors are shown once; the repeats count as omitted
            ("ERROR disk full\n".repeat(50), 1, "showing 1 of 1 distinct"),
            // Merged neighbours stand for all their lines
            ("same line\n".repeat(100), 0, "lines omitted) ..."),
        ] {
            let raw = around(&middle);
            let (out, _, _) = trim_piped(&raw, &logs());
            assert!(out.contains(notice), "{notice}:\n{out}");
            let (mut represented, mut omitted, mut errors) = (0, 0, 0);
            for line in out.lines() {
                if let Some(rest) = line.strip_prefix("... (") {
                    omitted = rest.split(' ').next().unwrap().parse::<usize>().unwrap();
                } else if !line.starts_with("[trm:") {
                    errors += usize::from(line.starts_with("ERROR"));
                    represented += line
                        .rsplit_once(" (x")
                        .map_or(1, |(_, n)| n.trim_end_matches(')').parse().unwrap());
                }
            }
            let total = raw.lines().count();
            assert_eq!(errors, errors_shown, "{out}");
            assert_eq!(represented + omitted, total, "{out}");
            assert!(
                out.contains(&format!(
                    "[trm: piped log ({total} lines, {omitted} omitted)"
                )),
                "{out}"
            );
        }
    }

    #[test]
    fn csv_and_tsv_keep_every_row() {
        let unique: String = (1..=200).map(|i| format!("u{i},{i}\n")).collect();
        assert_untouched(&format!("name,amount\n{unique}"));
        // Repeated rows are separate records, past the log cap too
        assert_untouched(&format!("name,amount\n{}", "ann,5\n".repeat(200)));
        assert_untouched(&format!(
            "name,note\n{}",
            "ann,\"a, quoted\nmultiline note\"\n".repeat(40)
        ));
        assert_untouched(&format!("id\tamount\n{}", "7\t5\n".repeat(200)));
        let wide: String = (1..=60).map(|i| format!("{i}\t{i}\tx\n")).collect();
        assert_untouched(&format!("a\tb\tc\n{wide}"));
        // Ragged tab-separated rows
        assert_untouched(&"a\tb\nc\td\te\n".repeat(40));
    }

    #[test]
    fn other_tables_are_not_treated_as_logs() {
        let markdown = format!("| a | b |\n|---|---|\n{}", "| 1 | 2 |\n".repeat(40));
        assert_untouched(&markdown);
        let psql = format!(" id | name\n----+------\n{}", "  1 | ann\n".repeat(40));
        assert_untouched(&psql);
        // A box table the preview cannot represent faithfully: two tables
        let table: String = (0..30).map(|i| format!("| {i:<2} |\n")).collect();
        let one = format!("+----+\n| id |\n+----+\n{table}+----+\n");
        assert_untouched(&format!("{one}{one}"));
    }

    #[test]
    fn sql_preview_keeps_shown_rows_and_footer_and_counts_the_rest() {
        let rows: Vec<String> = (0..30).map(|i| format!("| {i:<2} |")).collect();
        let raw = format!(
            "+----+\n| id |\n+----+\n{}\n+----+\n30 rows in set\n",
            rows.join("\n")
        );
        // Only on request: a preview cannot say whether an omitted row is the failing one
        let (same, kind, _) = trim_piped(&raw, &PipeOptions::default());
        assert_eq!((same.as_str(), kind), (raw.as_str(), "text"));
        let (out, kind, _) = trim_piped(&raw, &SUMMARY);
        assert_eq!(kind, "sql");
        let shown = out.lines().filter(|l| rows.iter().any(|r| r == l)).count();
        assert_eq!(shown, 13, "{out}");
        assert!(out.contains("(+17 rows omitted)"), "{out}");
        assert!(out.contains("30 rows in set"), "{out}");
    }

    #[test]
    fn trims_sql_box_table() {
        let mut lines = vec![
            "+----+-------+".to_string(),
            "| id | name  |".to_string(),
            "+----+-------+".to_string(),
        ];
        for i in 0..30 {
            lines.push(format!("| {i:<2} | row{i:<2} |"));
        }
        lines.push("+----+-------+".to_string());
        let raw = lines.join("\n");
        let (out, kind, _) = trim_piped(&raw, &SUMMARY);
        assert_eq!(kind, "sql");
        assert!(out.contains("(+17 rows omitted)"));
        assert!(out.contains("| 29 | row29 |"));
    }

    #[test]
    fn pipe_fails_open_on_malformed_json_and_unstructured_input() {
        let broken_json = "{\"items\": [1, 2, 3, ".repeat(100);
        let (out, _, mode) = trim_piped(&broken_json, &PipeOptions::default());
        assert_eq!(out, broken_json);
        assert_eq!(mode, "raw");

        let plain = "line one\nline two\nline three\n";
        let (out2, _, mode2) = trim_piped(plain, &PipeOptions::default());
        assert_eq!(out2, plain);
        assert_eq!(mode2, "raw");
    }
}
