use std::collections::{HashSet, VecDeque};
use std::io::{self, Read};
use std::ops::Range;

use crate::cargo_cmd::uncolored;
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
    // never binary data or UTF-16. A log can hold a stray NUL
    let nul = raw.iter().filter(|&&byte| byte == 0).count();
    if !opts.logs || nul > raw.len() / 10 || nul > 0 && std::str::from_utf8(raw).is_err() {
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
/// the first and last lines stay, and up to as many between them that look like a failure.
/// Words cannot prove one, so the notices only count.
fn trim_logs(lines: &[&[u8]], opts: &PipeOptions) -> Vec<u8> {
    let merged: Vec<&[&[u8]]> = lines.chunk_by(|a, b| a == b).collect();
    let cap = opts.max_lines.unwrap_or(120);
    let cut = merged.len().saturating_sub(cap);
    let start = if cut == 0 { merged.len() } else { cap / 2 };
    let middle = start..start + cut;
    let looks: Vec<Looks> = merged.iter().map(|same| looks(same[0])).collect();
    let kept = failures(&merged, &looks, middle.clone(), cap);

    let total = lines.len();
    let mut out: Vec<Vec<u8>> = Vec::new();
    let (mut omitted, mut errors) = (0, 0);
    let mut last_notice = None;
    for (at, same) in merged.iter().enumerate() {
        if !middle.contains(&at) || kept.contains(&at) {
            out.push(match same.len() {
                1 => same[0].to_vec(),
                count => [same[0], format!(" (x{count})").as_bytes()].concat(),
            });
            continue;
        }
        omitted += same.len();
        errors += same.len() * usize::from(looks[at] == Looks::Failed);
        if at + 1 == middle.end || kept.contains(&(at + 1)) {
            let mut notice = format!("[trm: {omitted} of {total} lines omitted here");
            if errors > 0 {
                notice.push_str(&format!(", {errors} look like errors"));
            }
            last_notice = Some(out.len());
            out.push((notice + "]").into_bytes());
            (omitted, errors) = (0, 0);
        }
    }
    if let Some(at) = last_notice {
        out[at].pop();
        out[at].extend(" — use --raw for all]".bytes());
    } else if merged.len() < total {
        let repeated = total - merged.len();
        let notice = format!("[trm: {repeated} repeated lines omitted — use --raw for all]");
        out.push(notice.into_bytes());
    }
    joined(&out)
}

/// Up to `most` rows of `middle`: errors with what stands around them, then lines that only
/// have such a word in a name, then warnings.
fn failures(
    rows: &[&[&[u8]]],
    looks: &[Looks],
    middle: Range<usize>,
    most: usize,
) -> HashSet<usize> {
    let mut kept = HashSet::new();
    // Some lines are very long
    let mut bytes = most.max(120).saturating_mul(140);
    let mut keep = |kept: &mut HashSet<usize>, at: usize, most: usize| {
        if !middle.contains(&at) || kept.contains(&at) {
            return true;
        }
        let left = bytes.checked_sub(rows[at][0].len());
        let fits = kept.len() < most && (left.is_some() || kept.is_empty());
        if fits {
            // The first line can be longer than that, and leaves the room to the others
            bytes = left.unwrap_or(bytes);
            kept.insert(at);
        }
        fits
    };
    // One of each kind first: they differ only in digits. What stands around a line just
    // outside is cut off too
    let mut seen = HashSet::new();
    let mut groups = [const { VecDeque::new() }; 4];
    for at in middle.start.saturating_sub(8)..(middle.end + 2).min(rows.len()) {
        if looks[at] == Looks::Fine {
            continue;
        }
        let first = seen.insert(without_digits(rows[at][0]));
        match looks[at] {
            Looks::Failed if first => groups[0].push_back(at),
            Looks::Failed => groups[1].push_back(at),
            Looks::Named if first => groups[2].push_back(at),
            Looks::Warned if first => groups[3].push_back(at),
            _ => {}
        }
    }
    for (nth, mut group) in groups.into_iter().enumerate() {
        // Half the room for lines, from both ends: the first may be the cause, the last the result
        let half = kept.len() + most.saturating_sub(kept.len()).div_ceil(2);
        let mut order = Vec::new();
        while let Some(first) = group.pop_front() {
            order.push(first);
            order.extend(group.pop_back());
        }
        let mut shown = order.clone();
        shown.retain(|&at| keep(&mut kept, at, half));
        // The next line of each, then the one after: it often names the place. A trace or a
        // block goes on while it is indented
        for distance in 1..=40 {
            shown.retain(|&at| {
                let next = at + distance;
                let more = distance <= 8
                    || rows.get(next - 1).is_some_and(|row| {
                        row[0].is_empty() || row[0].starts_with(b" ") || row[0].starts_with(b"\t")
                    });
                let goes_on = more && keep(&mut kept, next, most);
                if distance <= 2 {
                    keep(&mut kept, at.saturating_sub(distance), most);
                }
                goes_on
            });
        }
        // Errors one after another leave room
        for at in order.into_iter().filter(|_| nth == 0) {
            keep(&mut kept, at, most);
        }
    }
    kept
}

fn without_digits(line: &[u8]) -> Vec<u8> {
    let mut kind = line.to_vec();
    kind.dedup_by(|b, a| a.is_ascii_digit() && b.is_ascii_digit());
    for byte in &mut kind {
        if byte.is_ascii_digit() {
            *byte = b'0';
        }
    }
    kind
}

/// What the words of a line say.
#[derive(Clone, Copy, PartialEq)]
enum Looks {
    Fine,
    Warned,
    /// A failure only in a name, as in `Compiling ParseError.swift`
    Named,
    Failed,
}

fn looks(line: &[u8]) -> Looks {
    let line = String::from_utf8_lossy(line);
    let line = uncolored(&line);
    let line = line.trim();
    let text = line.to_ascii_lowercase();
    let marks = [
        "ok ",
        "--- pass",
        "=== run",
        "✓",
        "✔",
        "√",
        "◇ test ",
        "◇ suite ",
    ];
    let marked = marks.iter().any(|mark| text.starts_with(mark)) && !text.contains(['✗', '✘', '✖']);
    // `SyncTest > failsWhenEmpty() PASSED`, `test_a.py::test_error PASSED   [ 10%]`
    let named = |test: &str| test.contains(" > ") || test.contains("::");
    let shouted = line.split_once(" PASSED").is_some_and(|(test, rest)| {
        let rest = rest.trim_start();
        named(test) && (rest.is_empty() || rest.starts_with('['))
            || test.ends_with("%]") && named(rest)
    });
    if text.ends_with(" ... ok") || marked || shouted {
        return Looks::Fine;
    }
    // `got no error, want one`
    let wanted = text.contains("expected ") || text.contains("want ");
    let mut found = Looks::Fine;
    let mut read = 0;
    for (at, first) in text.bytes().enumerate() {
        if at < read {
            continue;
        }
        let is_word = |word: &&&str| text[at..].starts_with(**word);
        let Some(word) = failure_words(first).iter().find(is_word) else {
            continue;
        };
        let after = text[at + word.len()..].trim_start_matches(char::is_alphabetic);
        // The rest of `errorhandler` says nothing new
        if !word.ends_with(' ') {
            read = text.len() - after.len();
        }
        if !wanted && says_none(&text, at, word) {
            continue;
        }
        let in_name = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '/' | '.');
        let begins = !text[..at].ends_with(in_name);
        // The end of a sentence is no part of a name
        let ends = !after.starts_with(in_name) || matches!(after, ".") || after.starts_with(". ");
        // `KeyError: 'port'`
        if begins && ends || after == ":" || after.starts_with(": ") {
            return Looks::Failed;
        }
        found = Looks::Named;
    }
    let mut warnings = text.match_indices("warn");
    match found {
        Looks::Fine if warnings.any(|(at, word)| !says_none(&text, at, word)) => Looks::Warned,
        found => found,
    }
}

/// Whether what stands around the word at `at` says that there was none, as in `0 errors`,
/// `Failures: 0` or `"error":null`. In doubt there was one, as in `KeyError: 0`: a line too
/// many costs less than an error that is not shown.
fn says_none(text: &str, at: usize, word: &str) -> bool {
    let (before, rest) = text.split_at(at);
    let after = rest[word.len()..].trim_start_matches(char::is_alphabetic);
    let plural = rest[..rest.len() - after.len()].ends_with('s');
    // Not in `level=error count=0`
    !before.ends_with('=')
        && (counts_none(before, after, plural) || has_no_value(before, after, plural, word))
}

/// `0 errors`, `no failures`, `without any errors`, `12 passed, 0 tests failed`.
fn counts_none(before: &str, after: &str, plural: bool) -> bool {
    let Some(before) = before.strip_suffix(' ') else {
        return false;
    };
    let mut fillers = [" any", " tests"].iter();
    let filled = fillers.find_map(|filler| before.strip_suffix(filler));
    let before = filled.unwrap_or(before);
    let (rest, count) = before.rsplit_once(' ').unwrap_or(("", before));
    match count.trim_start_matches(['(', '[']) {
        "no" | "without" => true,
        "0" | "zero" => {
            // `Worker 0 failed` counts nothing
            let counts = plural
                || rest.is_empty()
                || rest.ends_with([',', ';', '|', '.'])
                || [" and", " with"].iter().any(|word| rest.ends_with(word));
            // The 0 of `Passed: 0 Failed: 5` belongs to another word
            let own = after.trim_start().starts_with(|c: char| c.is_ascii_digit());
            counts && !own && !after.starts_with([':', '=']) && !after.starts_with(" to ")
        }
        _ => false,
    }
}

/// `"error":null`, `errors=0`, `Failures: 0`, `error rate: 0%`.
fn has_no_value(before: &str, after: &str, plural: bool, word: &str) -> bool {
    // `error_count=0`, `"failed_jobs":0`
    let in_name = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    let end = after.bytes().take(40).position(|byte| !in_name(byte));
    let field = end
        .map(|end| &after[end..])
        .filter(|rest| after.starts_with('_') && rest.starts_with(['=', '"']));
    let after = field.unwrap_or(after);
    let quoted = after.strip_prefix(['"', '\'']);
    let rate = after.strip_prefix(" rate").or(after.strip_prefix(" count"));
    let after = quoted.or(rate).unwrap_or(after);
    let value = after.trim_start_matches([':', '=', ' ']);
    let mark = &after[..after.len() - value.len()];
    if mark.is_empty() {
        return false;
    }

    let more = value.trim_start_matches(['0', '.']);
    let zero = value[..value.len() - more.len()].parse::<f64>().is_ok();
    let more = if zero {
        more.strip_prefix('%').unwrap_or(more)
    } else {
        let nothing = ["null", "nil", "<nil>", "none", "false", "\"\"", "[]", "{}"];
        match nothing.iter().find_map(|none| value.strip_prefix(none)) {
            Some(more) => more,
            None => return false,
        }
    };

    // The end comes next, or another item, or more about this one
    let next = more.trim_start();
    let spaced = next.len() < more.len();
    let is_item = |text: &str| {
        let mut marks = text
            .chars()
            .skip_while(|c| !c.is_whitespace() && !":=".contains(*c));
        text.starts_with(char::is_alphabetic) && marks.next().is_some_and(|c| ":=".contains(c))
    };
    let ends = next.is_empty()
        || next.starts_with([',', ';', ')', '}', ']', '|'])
        || spaced && is_item(next);
    let before = before.trim_end();
    if quoted.is_some() || mark.contains('=') {
        ends || spaced
    } else if plural || rate.is_some() {
        ends || zero && spaced && !next.starts_with(['=', '!', '<', '>'])
    } else if ["error", "exception", "panic"].contains(&word) {
        // In an object, not after the name of an exception
        ends && before.ends_with(['{', '(', '[', ',']) || before.is_empty() && next == ","
    } else {
        // `Tests failed: 0`, not `Request failed: 0`
        zero && ends && !before.ends_with(|c: char| c.is_alphabetic() && c != 's')
    }
}

/// What a line that reports a failure contains in lower case, by the first letter.
fn failure_words(first: u8) -> &'static [&'static str] {
    match first {
        b'a' => &["abort"],
        b'c' => &["cannot ", "could not ", "crash", "critical"],
        b'd' => &["denied"],
        b'e' => &["err!", "error", "exception"],
        b'f' => &["fail", "fatal"],
        b'k' => &["killed"],
        b'n' => &["no such file", "not found", "not ok", "not permitted"],
        b'o' => &["out of memory"],
        b'p' => &["panic"],
        b'r' => &["refused"],
        b's' => &["segfault", "segmentation fault"],
        b't' => &["timed out", "traceback"],
        b'u' => &[
            "unable to ",
            "uncaught",
            "undefined",
            "unhandled",
            "unreachable",
            "unresolved",
        ],
        _ => &[],
    }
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
        // UTF-16 and binary data are shown as they are, a log with a stray NUL is still one
        let utf16 = "a\0\n\0".repeat(400);
        assert_eq!(trim_piped(&utf16, &logs()), (utf16, "text", "raw"));
        let binary = [b"\x89PNG\0\xff\n".repeat(400), vec![b'\n'; 9000]].concat();
        assert_eq!(super::trim_piped(&binary, &logs()).0, binary);
        let stray = format!("{}\0\n{}", numbered("a", 300), numbered("b", 300));
        assert_eq!(cut(&stray).lines().count(), 121);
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

    fn numbered(prefix: &str, n: usize) -> String {
        (0..n).map(|i| format!("{prefix} {i}\n")).collect()
    }

    /// The output of `--logs`, with the lines it shows and those it counts adding up.
    fn cut(raw: &str) -> String {
        let (out, _, _) = trim_piped(raw, &logs());
        let mut counted = 0;
        let mut source = raw.lines();
        for line in out.lines() {
            if let Some(notice) = line.strip_prefix("[trm: ") {
                let omitted: usize = notice.split(' ').next().unwrap().parse().unwrap();
                assert!(notice.contains(" lines omitted here"), "{line}");
                counted += omitted;
                source.nth(omitted - 1).unwrap();
            } else {
                // In its place, as it was
                assert_eq!(source.next(), Some(line), "{out}");
                counted += 1;
            }
        }
        assert_eq!(counted, raw.lines().count(), "{out}");
        out
    }

    #[test]
    fn a_cut_log_keeps_its_first_and_last_lines_and_counts_the_rest() {
        // Merged neighbours count as all the lines they stand for
        for (middle, omitted) in [(numbered("step", 40), 80), ("disk full\n".repeat(50), 90)] {
            let raw = format!("{}{middle}{}", numbered("head", 80), numbered("tail", 80));
            let (out, _, _) = trim_piped(&raw, &logs());
            let tail: String = (20..80).map(|i| format!("tail {i}\n")).collect();
            let total = raw.lines().count();
            assert_eq!(
                out,
                format!(
                    "{}[trm: {omitted} of {total} lines omitted here — use --raw for all]\n{tail}",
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
            "same (x9)\n[trm: 88 of 99 lines omitted here — use --raw for all]\nn 88\nn 89\n"
        );
    }

    #[test]
    fn a_failure_in_the_middle_of_a_log_stays_with_its_context() {
        let rust = "error[E0308]: mismatched types\n  --> src/runner.rs:418:17\n   |\n418 |     let value: usize = result;\n   |                -----   ^^^^^^ expected `usize`, found `String`\n";
        let python = "Traceback (most recent call last):\n  File \"example.py\", line 42, in <module>\n    main()\n  File \"example.py\", line 30, in main\n    load(path)\nKeyError: 'port'\n";
        for block in [
            "ERROR: boom\n",
            rust,
            python,
            "main.cpp:42:15: fatal error: 'missing.h' file not found\n",
            "\u{1b}[0;31mzsh: segmentation fault\u{1b}[0m  ./app\n",
            "--- FAIL: TestParser (0.00s)\n    parser_test.go:42: expected nil, got EOF\n",
            "Tests run: 9, Failures: 2, Errors: 0\n",
            "npm ERR! code ELIFECYCLE\n",
            "not ok 3 - parses\n",
            "3 failed, 5 passed, 0 errors\n",
            "warning: unused variable: `x`\n  --> src/a.rs:3:9\n",
        ] {
            for at in [59, 60, 1200, 2939, 2940] {
                let raw = format!(
                    "{}{block}{}",
                    numbered("compiling module", at),
                    numbered("linking object", 3000 - at)
                );
                let out = cut(&raw);
                assert!(out.contains(block), "{at}: {out}");
                assert!(out.len() < raw.len() / 4, "{at}: {}", out.len());
            }
        }
    }

    #[test]
    fn failures_that_differ_only_in_digits_are_shown_while_there_is_room() {
        for lines in [
            [
                "src/app.ts(12,5): error TS2304: Cannot find name 'foo'.",
                "src/app.ts(40,9): error TS2304: Cannot find name 'foo'.",
            ],
            ["test case_3 ... FAILED", "test case_17 ... FAILED"],
            [
                "error[E0308]: mismatched types\n  --> src/a.rs:4:9",
                "error[E0308]: mismatched types\n  --> src/b.rs:71:20",
            ],
        ] {
            let raw = format!(
                "{}{}\n{}{}\n{}",
                numbered("a", 400),
                lines[0],
                numbered("b", 300),
                lines[1],
                numbered("c", 400)
            );
            let out = cut(&raw);
            for line in lines {
                assert!(out.contains(line), "{out}");
            }
        }
    }

    #[test]
    fn a_failure_goes_on_while_its_lines_are_indented() {
        let frames: String = (0..12)
            .map(|i| format!("  File \"app.py\", line {i}, in f{i}\n    f{i}()\n    ~~^^\n"))
            .collect();
        let python = format!("Traceback (most recent call last):\n{frames}KeyError: 'port'\n");
        let jest = "FAIL src/merge.test.js\n  \u{25CF} merge \u{203A} keeps both\n\n    expect(received).toBe(expected) // Object.is equality\n\n    Expected: 3\n    Received: 2\n\n      3 | test('keeps both', () => {\n    > 5 |   expect(merge(a, b)).toBe(3);\n        |                       ^\n\n      at Object.<anonymous> (src/merge.test.js:5:13)\n";
        let java = format!(
            "Exception in thread \"main\" java.lang.IllegalStateException: closed\n{}",
            (0..20)
                .map(|i| format!("\tat app.Main.f{i}(Main.java:{i})\n"))
                .collect::<String>()
        );
        for block in [&python, jest, &java] {
            let out = cut(&format!(
                "{}{block}{}",
                numbered("a", 400),
                numbered("b", 400)
            ));
            assert!(out.contains(block), "{out}");
        }
    }

    #[test]
    fn a_failure_is_found_among_names_that_sound_like_one() {
        let xctest = |c: char| {
            let name = format!("Test Case '-[T test{c}ThrowsError]'");
            format!("{name} started.\n{name} passed (0.001 seconds).\n")
        };
        let files = |c: char| format!("Compiling App {c}Error.swift\nRunning {c}/error_test.go\n");
        let json = |c: char| -> String {
            ["null", "\"\"", "[]", "false", "0"]
                .map(|none| {
                    format!("{{\"level\":\"info\",\"msg\":\"got {c}\",\"error\":{none}}}\n")
                })
                .concat()
        };
        let noises: [&dyn Fn(char) -> String; 3] = [&xctest, &files, &json];
        for noise in noises {
            let before: String = ('A'..='z')
                .filter(char::is_ascii_alphabetic)
                .map(noise)
                .collect();
            let after: String = ('\u{3b1}'..='\u{3c9}')
                .chain('\u{430}'..='\u{44f}')
                .map(noise)
                .collect();
            for failure in [
                "SyncTests.swift:42: error: -[T testMerge] : XCTAssertEqual failed",
                "{\"level\":\"error\",\"msg\":\"query\",\"error\":\"connection refused\"}",
                "Worker 0 failed",
                "kafka-0 failed to start",
                "Installing openssl 3.0.0 failed",
                "test_0 FAILED",
                "error: 0 tests found",
                "error: 0 is not a valid port",
                "connection refused: 0.0.0.0",
                "error rate 0.5%",
                "Worker 0 failed 3 times",
                "Tests FAILED, 3 PASSED",
                "exited without output: failed",
                "Caught a divide by zero error at main.c:3",
                "error: none of the patterns matched",
                "error: null pointer",
                "java.lang.NullPointerException: null",
                "KeyError: 0",
                "KeyError: None",
                "AssertionError: 0 != 1",
                "Assertion failed: 0 == 1",
                "Failures: 0 Errors: 3",
                "Passed: 0 Failed: 5",
                "status: 0 error: connection reset",
                "Request failed: {}",
                "Upload failed: null",
                "2026-12-29T10:00:00Z ERROR null",
                "ERROR: quality gate NOT PASSED",
                "foo_test.go:12: got no error, want one",
                "Expected no error but got 3",
                "task: 0 failed to start",
                "Request failed: 0",
                "panic: 0",
                "java.lang.NullPointerException: null, requestId=abc",
                "Error: 0, message: connection reset",
                "Total 5 passed 0 failed 5",
                "errors 0 failures 3",
                "rank: 0 failed with exit code 1",
                "\u{2713} 12 passed, \u{2717} 3 failed",
                "\u{25C7}  Failed to install dependencies",
                "CRITICAL:root:disk is full",
                "Uncaught (in promise) null",
                "Unhandled Rejection at: Promise { <rejected> null }",
                "level=error count=0",
                "db1 : ok=5    changed=2    unreachable=1    failed=0    skipped=0",
            ] {
                let raw = format!(
                    "{}{before}{}{failure}\n{}{after}{}",
                    numbered("a", 90),
                    numbered("b", 20),
                    numbered("c", 20),
                    numbered("d", 90)
                );
                let out = cut(&raw);
                assert!(out.contains(failure), "{failure}: {out}");
            }
        }
    }

    #[test]
    fn a_notice_counts_the_failures_it_leaves_out() {
        let raw = numbered("ERROR disk full", 400) + &numbered("step", 200);
        let out = cut(&raw);
        let shown = out.lines().filter(|line| line.starts_with("ERROR")).count();
        let counted: usize = out
            .lines()
            .filter_map(|line| {
                line.split_once(" lines omitted here, ")?
                    .1
                    .split(' ')
                    .next()
            })
            .map(|count| count.parse::<usize>().unwrap())
            .sum();
        assert_eq!(shown + counted, 400, "{out}");
        assert!(out.contains(" look like errors]"), "{out}");
    }

    #[test]
    fn a_small_limit_still_shows_a_failure() {
        let block = "error[E0308]: mismatched types\n  --> src/runner.rs:418:17\n";
        let raw = format!("{}{block}{}", numbered("a", 300), numbered("b", 300));
        for (limit, expected) in [(1, "error[E0308]"), (2, block), (10, block)] {
            let opts = PipeOptions {
                max_lines: Some(limit),
                ..logs()
            };
            let (out, _, _) = trim_piped(&raw, &opts);
            assert!(out.contains(expected), "{limit}: {out}");
            let notices = out.lines().filter(|line| line.starts_with("[trm")).count();
            assert!(out.lines().count() - notices <= 2 * limit, "{limit}: {out}");
        }
        // A very long one too
        let long = format!("ERROR rejected: {}\n", "x".repeat(40_000));
        let out = cut(&format!(
            "{}{long}{}",
            numbered("a", 900),
            numbered("b", 900)
        ));
        assert!(out.contains(&long));
    }

    #[test]
    fn a_flood_of_failures_stays_short_and_shows_different_ones() {
        // The first and the last, and none of the thousands like them
        let warnings: String = (0..500)
            .map(|i| format!("warning: unused variable: `v{i}`\n  --> src/a{i}.rs:{i}:9\n\n"))
            .collect();
        let raw = format!(
            "{}{warnings}error: first cause\n{}{warnings}error: last result\n{}",
            numbered("step", 90),
            numbered("ERROR disk full", 100_000),
            numbered("step", 90)
        );
        let out = cut(&raw);
        for line in ["error: first cause\n", "error: last result\n"] {
            assert!(out.contains(line), "{out}");
        }
        assert!(out.lines().count() < 300, "{out}");
        // Failures with nothing in common, and very long ones
        let word = |i: usize| -> String {
            (0..4)
                .map(|n| char::from(b'a' + (i >> (4 * n) & 15) as u8))
                .collect()
        };
        let distinct: String = (0..20_000)
            .map(|i| format!("ERROR {}\n", word(i)))
            .collect();
        assert!(cut(&distinct).lines().count() < 300);
        // One after another they leave no room for lines around them to use
        let errors: String = (0..220)
            .map(|i| format!("src/{}.ts(4,7): error TS2339\n", word(i)))
            .collect();
        assert_eq!(cut(&errors), errors);
        let long: String = (0..400)
            .map(|i| format!("ERROR {} {}\n", word(i), "x".repeat(3000)))
            .collect();
        let shown = cut(&long).len();
        assert!(shown < 120 * 3100 + 20_000, "{shown}");
    }

    /// As in a crash of Node, which prints the line of the bundle first.
    #[test]
    fn a_very_long_line_does_not_use_up_the_room_of_an_error() {
        let long = format!(
            "{{\"level\":\"error\",\"body\":\"{}\"}}\n",
            "x".repeat(20_000)
        );
        let error = "TypeError: Cannot read properties of undefined\n    at run (b.js:1:7)\n";
        for middle in [[&long, error].concat(), [error, &long].concat()] {
            let raw = format!("{}{middle}{}", numbered("a", 200), numbered("b", 200));
            let out = cut(&raw);
            assert!(out.contains(error), "{}", out.len());
            assert!(out.len() < 30_000, "{}", out.len());
        }
    }

    #[test]
    fn a_very_long_line_is_looked_at_once() {
        let start = std::time::Instant::now();
        for item in [
            "{id:1,error:null,errorCount:0},",
            "error_",
            "error:0,x",
            "errors=0,",
        ] {
            cut(&item.repeat(200_000 / item.len()));
        }
        assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
    }

    #[test]
    fn a_line_that_reports_no_failure_is_not_taken_for_one() {
        for line in [
            "0 errors, 0 warnings",
            "no errors found",
            "Found 0 errors. Watching for file changes.",
            "Executed 5 tests, with 0 failures (0 unexpected) in 0.1 (0.2) seconds",
            "time=1 level=info error=\"\" status=200",
            "test result: ok. 12 passed; 0 failed; 0 ignored",
            "[INFO] Tests run: 5, Failures: 0, Errors: 0, Skipped: 0",
            "test parser::reports_an_error ... \u{1b}[32mok\u{1b}[m",
            "ok 4 - throws an exception",
            "--- PASS: TestPanic (0.00s)",
            "level=info msg=\"batch finished\" rows=1 errors=0 took=1ms",
            "db1 : ok=5    changed=2    unreachable=0    failed=0    skipped=0",
            "failed: 0\tskipped: 1",
            "| failed: 0 | skipped: 1 |",
            "Errors: 0. Warnings: 0.",
            "Failures: 0 Errors: 0",
            "errors: 0 in 12 files",
            "processed=7 error_count=0 took=1ms",
            "0 tests failed",
            "No tests failed.",
            "Without any errors",
            "{\"failed_jobs\":0,\"error_rate\":0.0,\"id\":7}",
            "level=info error=<nil> n=1",
            "finished without errors",
            "done with zero failures",
            "completed without any errors",
            "100% tests passed, 0 tests failed out of 12",
            "0 errors, as expected",
            "Tests failed: 0",
            "Failed: 0",
            "{ data: [ 1 ], error: null }",
            "data: 1, error: null, status: 200",
            "error: null,",
            "{'data': 1, 'error': None}",
            "error rate 0.00%",
            "error rate: 0% of requests",
            "SyncTest > failsWhenEmpty() PASSED",
            "tests/test_api.py::test_status[error] PASSED                     [ 10%]",
            "[gw0] [ 10%] PASSED tests/test_api.py::test_status[error]",
            "\u{25C7} Test \"returns an error when empty\" started.",
            "\u{221A} returns an error when empty (3 ms)",
        ] {
            let raw = format!("{}{line}\n{}", numbered("a", 300), numbered("b", 300));
            let out = cut(&raw);
            assert!(!out.contains(line), "{out}");
            assert_eq!(out.lines().count(), 121, "{out}");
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
