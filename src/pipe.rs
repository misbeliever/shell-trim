use std::io::{self, Read};

use crate::cli::PipeOptions;
use crate::json::{JsonParser, JsonValue};
use crate::telemetry;

pub fn run(opts: &PipeOptions) -> Result<(), String> {
    let mut stdin = io::stdin().lock();
    // Enough for the statistics to tell JSON from text
    let mut raw_bytes_vec = Vec::new();
    (&mut stdin)
        .take(8192)
        .read_to_end(&mut raw_bytes_vec)
        .map_err(read_failed)?;
    if raw_bytes_vec.is_empty() {
        return Ok(());
    }

    // Nothing to change: copy it through as it arrives, so memory does not grow with it
    if opts.raw || opts.all || (!opts.summary && !opts.logs) {
        return pass_through(opts, &raw_bytes_vec, stdin);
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

/// Print stdin unchanged.
fn pass_through(opts: &PipeOptions, head: &[u8], mut rest: impl Read) -> Result<(), String> {
    let start = head.trim_ascii_start();
    let kind = if start.starts_with(b"{") || start.starts_with(b"[") {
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
        crate::output::write(chunk)?;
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
    if opts.log_stats {
        // As `str::lines` counts them for text: a last line without a newline counts too
        let total_lines = if opts.raw || opts.all {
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
    // Plain text, CSV and logs can look identical, so only a request changes them, and
    // never what is not all text
    if !opts.logs || raw.contains(&0) {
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

/// A preview of one MySQL-style box table: its header, 13 intact lines, a count of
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
    let omitted = format!("| ... (+{} lines omitted) ... |", data.len() - 13);
    let summary = format!(
        "[trm: table of {} lines, a preview, not every line (13 shown) — run without --summary or with --raw for the full table]",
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

/// Merges equal neighbours only, as a differing digit or timestamp is data. Over the limit,
/// the first and last lines stay.
fn trim_logs(lines: &[&[u8]], opts: &PipeOptions) -> Vec<u8> {
    let merged: Vec<&[&[u8]]> = lines.chunk_by(|a, b| a == b).collect();
    let cap = opts.max_lines.unwrap_or(120);
    let cut = merged.len().saturating_sub(cap);
    let (head, rest) = merged.split_at(if cut == 0 { merged.len() } else { cap / 2 });
    let (middle, tail) = rest.split_at(cut);

    let shown = |same: &&[&[u8]]| match same.len() {
        1 => same[0].to_vec(),
        count => [same[0], format!(" (x{count})").as_bytes()].concat(),
    };
    let mut out: Vec<Vec<u8>> = head.iter().map(shown).collect();
    let total = lines.len();
    if cut > 0 {
        let omitted: usize = middle.iter().map(|same| same.len()).sum();
        let notice = format!("[trm: {omitted} of {total} lines left out here — use --raw for all]");
        out.push(notice.into_bytes());
        out.extend(tail.iter().map(shown));
    } else if merged.len() < total {
        let notice =
            format!("[trm: collapsed duplicate lines ({total} lines total) — use --raw for full]");
        out.push(notice.into_bytes());
    }
    joined(&out)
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
    fn collapses_repeated_logs_around_a_line_of_its_own() {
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
        // Text that is not all text is shown as it is
        let (out, _, mode) = trim_piped(&format!("{}\0", "a\n".repeat(40)), &logs());
        assert_eq!((out.len(), mode), (81, "raw"));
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
    fn a_cut_log_keeps_its_first_and_last_lines_and_counts_the_rest() {
        let numbered = |prefix: &str, n: usize| -> String {
            (0..n).map(|i| format!("{prefix} {i}\n")).collect()
        };
        // Merged neighbours count as all the lines they stand for, whatever they say
        for (middle, omitted) in [
            (numbered("ERROR", 40), 80),
            ("ERROR disk full\n".repeat(50), 90),
        ] {
            let raw = format!("{}{middle}{}", numbered("head", 80), numbered("tail", 80));
            let (out, _, _) = trim_piped(&raw, &logs());
            let tail: String = (20..80).map(|i| format!("tail {i}\n")).collect();
            let total = raw.lines().count();
            assert_eq!(
                out,
                format!(
                    "{}[trm: {omitted} of {total} lines left out here — use --raw for all]\n{tail}",
                    numbered("head", 60)
                )
            );
        }
        let limit = PipeOptions {
            max_lines: Some(3),
            ..logs()
        };
        let (out, _, _) = trim_piped(&("same\n".repeat(9) + &numbered("n", 90)), &limit);
        assert_eq!(
            out,
            "same (x9)\n[trm: 88 of 99 lines left out here — use --raw for all]\nn 88\nn 89\n"
        );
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
        assert!(out.contains("(+17 lines omitted)"), "{out}");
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
        assert!(out.contains("(+17 lines omitted)"));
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
