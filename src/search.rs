use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

use crate::cli::SearchOptions;
use crate::config::Config;
use crate::lang::Language;
use crate::outline;
use crate::telemetry;

const DEFAULT_MAX_FILES_LIST: usize = 80;
const AUTO_BLOCK_MAX_MATCHES: usize = 3;
const BLOCK_MAX_SPAN_LINES: usize = 60;
const BLOCK_FALLBACK_RADIUS: usize = 8;
const BLOCK_TOTAL_LINE_CAP: usize = 120;

pub fn run(opts: &SearchOptions) -> Result<ExitCode, String> {
    if opts.grep {
        return run_grep(opts);
    }
    let is_files_mode = opts.rg_args.iter().any(|a| {
        matches!(
            a.as_str(),
            "--files" | "-l" | "--files-with-matches" | "--files-without-match"
        )
    });
    let is_count_mode = opts
        .rg_args
        .iter()
        .any(|a| matches!(a.as_str(), "-c" | "--count" | "--count-matches"));

    // Rows trm cannot read back are rg's own output, untouched
    let plain = opts.raw || has_other_row_form(&opts.rg_args);
    let parsed = !plain && !is_files_mode && !is_count_mode;

    let mut cmd = Command::new("rg");
    cmd.stdin(Stdio::inherit());
    cmd.arg("--color=never");
    if parsed {
        // A NUL after each path: paths may contain `:12:` or `-2-` themselves
        cmd.args(["--no-heading", "--with-filename", "--line-number", "--null"]);
    }
    cmd.args(&opts.rg_args);

    let output = cmd.output().map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            "ripgrep ('rg') not found in PATH".to_string()
        } else {
            format!("failed to run rg: {e}")
        }
    })?;

    if !output.stderr.is_empty() {
        let _ = io::stderr().write_all(&output.stderr);
    }

    let code = output.status.code().unwrap_or(1);
    if output.stdout.is_empty() {
        return Ok(ExitCode::from(code as u8));
    }

    let raw_str = String::from_utf8_lossy(&output.stdout);
    // What rg would have printed without `--null`
    let native = if parsed {
        restore_separators(&output.stdout)
    } else {
        output.stdout.clone()
    };
    let raw_bytes = native.len();

    let has_explicit_context = opts.rg_args.iter().any(|a| {
        matches!(
            a.as_str(),
            "-C" | "-A" | "-B" | "--context" | "--after-context" | "--before-context"
        ) || a.starts_with("-C")
            || a.starts_with("-A")
            || a.starts_with("-B")
    });

    // `None` returns the native bytes
    let (rendered, eff_mode) = if plain || is_count_mode {
        (None, "raw")
    } else if is_files_mode {
        let formatted = format_files_list(&raw_str, opts.all);
        if formatted.len() >= raw_bytes {
            (None, "raw")
        } else {
            (Some(formatted), if opts.all { "all" } else { "files" })
        }
    } else {
        // Auto-expand to enclosing function/context blocks when 1..=3 matches (or --block forced)
        let try_block = match opts.block {
            Some(true) => true,
            Some(false) => false,
            None => !has_explicit_context && !opts.all && opts.max_chars.is_none(),
        };
        if try_block {
            if let Some(expanded) = try_expand_blocks(&raw_str, opts.block == Some(true)) {
                (Some(expanded), "block")
            } else {
                format_grouped_or_raw(&raw_str, raw_bytes, opts)
            }
        } else {
            format_grouped_or_raw(&raw_str, raw_bytes, opts)
        }
    };

    let bytes = rendered.as_ref().map_or(&native[..], |s| s.as_bytes());
    let out_bytes = bytes.len();
    crate::output::write(bytes)?;

    if opts.log_stats {
        let query_key = extract_query_key(&opts.rg_args);
        let req_mode = if opts.raw {
            "raw"
        } else if opts.all {
            "all"
        } else {
            "auto"
        };
        let total_lines = raw_str_line_count(&output.stdout);
        // `rg:block` intentionally adds enclosing context to save a follow-up `read` turn;
        // log neutral baseline (`out_bytes`) like `read:slice` so it neither inflates nor penalizes net%.
        let logged_raw = if eff_mode == "block" {
            out_bytes
        } else {
            raw_bytes
        };
        telemetry::log_search_event(
            "rg",
            &query_key,
            &opts.rg_args,
            req_mode,
            eff_mode,
            total_lines,
            logged_raw,
            out_bytes,
        );
    }

    Ok(ExitCode::from(code as u8))
}

/// grep's flags, pattern syntax and file selection differ from ripgrep's, so run the
/// real tool. Its output may feed a script, so it is intercepted and cut only when a limit
/// is asked for and every flag is known to be safe to shorten.
fn run_grep(opts: &SearchOptions) -> Result<ExitCode, String> {
    let req_mode = if opts.raw {
        "raw"
    } else if opts.all {
        "all"
    } else {
        "auto"
    };
    let log = |eff_mode: &str, lines: usize, raw_bytes: usize, out_bytes: usize| {
        if opts.log_stats {
            telemetry::log_search_event(
                "grep",
                &extract_query_key(&opts.rg_args),
                &opts.rg_args,
                req_mode,
                eff_mode,
                lines,
                raw_bytes,
                out_bytes,
            );
        }
    };
    let limited = (opts.max_total.is_some() || opts.max_chars.is_some())
        && !opts.raw
        && !opts.all
        && is_shortenable_grep(opts.rg_args.iter().map(String::as_str));
    if !limited {
        // Sizes are unknown: grep writes straight to our stdout
        log("raw", 0, 0, 0);
        let mut cmd = Command::new("grep");
        cmd.args(&opts.rg_args);
        return crate::output::exec_native(cmd);
    }

    // grep holds output back when writing to a pipe unless told otherwise
    let mut cmd = Command::new("grep");
    cmd.arg("--line-buffered")
        .args(&opts.rg_args)
        .stdout(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to run grep: {e}"))?;
    let stdout = child.stdout.take().ok_or("grep stdout not captured")?;
    let sizes = stream_capped(
        BufReader::new(stdout),
        opts.max_total.unwrap_or(usize::MAX),
        opts.max_chars.unwrap_or(usize::MAX),
    );
    if sizes.is_err() {
        let _ = child.kill();
    }
    let status = child
        .wait()
        .map_err(|e| format!("failed to wait for grep: {e}"))?;
    let (lines, raw_bytes, out_bytes) = sizes?;

    if raw_bytes > 0 {
        let eff_mode = if out_bytes < raw_bytes {
            "grouped"
        } else {
            "raw"
        };
        log(eff_mode, lines, raw_bytes, out_bytes);
    }

    // grep uses 1 for "no match", so death by signal must report 2
    Ok(ExitCode::from(status.code().unwrap_or(2) as u8))
}

/// Print each line as it arrives, so a search that times out still shows its matches.
/// Returns (input lines, input bytes, output bytes).
fn stream_capped(
    mut input: impl BufRead,
    max_total: usize,
    max_chars: usize,
) -> Result<(usize, usize, usize), String> {
    let (mut lines, mut raw_bytes, mut out_bytes) = (0usize, 0usize, 0usize);
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = input
            .read_until(b'\n', &mut line)
            .map_err(|e| format!("failed to read grep output: {e}"))?;
        if read == 0 {
            break;
        }
        lines += 1;
        raw_bytes += read;
        if lines > max_total {
            continue;
        }
        let text = line.strip_suffix(b"\n").unwrap_or(&line);
        // Short and binary lines keep their original bytes
        let cut = (text.len() > max_chars && !text.contains(&0))
            .then(|| truncate_clean(&String::from_utf8_lossy(text), max_chars) + "\n")
            .filter(|cut| cut.len() < line.len());
        let shown = cut.as_ref().map_or(&line[..], |cut| cut.as_bytes());
        crate::output::write_flush(shown)?;
        out_bytes += shown.len();
    }
    let omitted = lines.saturating_sub(max_total);
    if omitted > 0 {
        let notice = format!("[trm: +{omitted} more lines — pass --all]\n");
        crate::output::write_flush(notice.as_bytes())?;
        out_bytes += notice.len();
    }
    Ok((lines, raw_bytes, out_bytes))
}

/// grep output may be shortened only when every flag just selects files or lines.
/// Anything else, known or not, runs exactly like grep. Shared with the hook.
pub(crate) fn is_shortenable_grep<'a>(args: impl IntoIterator<Item = &'a str>) -> bool {
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if ["--include=", "--exclude=", "--exclude-dir="]
            .iter()
            .any(|p| arg.starts_with(p))
        {
            continue;
        }
        let Some(flags) = arg.strip_prefix('-').filter(|f| !f.is_empty()) else {
            continue; // pattern, path, or stdin
        };
        let letters = flags.trim_end_matches(|c: char| c.is_ascii_digit());
        let count = &flags[letters.len()..];
        let context = letters.strip_suffix(['A', 'B', 'C']);
        let switches = context.unwrap_or(letters);
        if !switches.chars().all(|c| "rRniwxEFHIsv".contains(c)) {
            return false;
        }
        let count_ok = match context {
            Some(_) if count.is_empty() => args
                .next()
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())),
            Some(_) => true,
            None => count.is_empty(),
        };
        if !count_ok {
            return false;
        }
    }
    true
}

fn raw_str_line_count(bytes: &[u8]) -> usize {
    bytes.iter().filter(|&&b| b == b'\n').count().max(1)
}

fn format_grouped_or_raw(
    raw_str: &str,
    raw_bytes: usize,
    opts: &SearchOptions,
) -> (Option<String>, &'static str) {
    let cfg = Config::load();
    let max_total = if opts.all {
        usize::MAX
    } else {
        opts.max_total.unwrap_or(cfg.rg_max_total)
    };
    let per_file = if opts.all {
        usize::MAX
    } else {
        opts.per_file.unwrap_or(cfg.rg_per_file)
    };
    let max_chars = opts.max_chars.unwrap_or(cfg.rg_max_chars);
    let formatted = format_matches(raw_str, max_total, per_file, max_chars);
    match formatted {
        Some(formatted) if formatted.len() < raw_bytes => {
            (Some(formatted), if opts.all { "all" } else { "grouped" })
        }
        _ => (None, "raw"),
    }
}

/// When a search is laser-focused (1..=3 hits, or `--block` forced), expand each hit to its
/// enclosing function/method block (or ±8 raw lines) so the agent can edit in 1 tool call.
fn try_expand_blocks(raw: &str, forced: bool) -> Option<String> {
    let mut hits: Vec<(&str, usize)> = Vec::new();
    for line in raw.lines() {
        if let Some((path, num_s, ':', _)) = parse_rg_line(line)
            && let Ok(n) = num_s.parse::<usize>()
        {
            hits.push((path, n));
        }
    }
    if hits.is_empty() {
        return None;
    }
    if !forced && hits.len() > AUTO_BLOCK_MAX_MATCHES {
        return None;
    }

    let mut out = String::new();
    let mut emitted_blocks: Vec<(String, usize, usize)> = Vec::new();
    let mut total_lines_emitted = 0usize;

    for (path, line_num) in hits.iter().take(AUTO_BLOCK_MAX_MATCHES) {
        let Ok(content) = fs::read_to_string(path) else {
            return None;
        };
        let raw_lines = crate::read::split_lines_preserving_cr(&content);
        if raw_lines.is_empty() || *line_num == 0 || *line_num > raw_lines.len() {
            continue;
        }
        let clean_lines: Vec<&str> = raw_lines
            .iter()
            .map(|l| l.strip_suffix('\r').unwrap_or(l))
            .collect();
        let lang = Language::detect(path, None);
        let (start, end) =
            outline::enclosing_block(&clean_lines, lang, *line_num, BLOCK_MAX_SPAN_LINES)
                .unwrap_or_else(|| {
                    let s = line_num.saturating_sub(BLOCK_FALLBACK_RADIUS).max(1);
                    let e = (*line_num + BLOCK_FALLBACK_RADIUS).min(raw_lines.len());
                    (s, e)
                });

        // Deduplicate if another hit already covered this exact block
        if emitted_blocks
            .iter()
            .any(|(p, s, e)| p == path && *s <= *line_num && *line_num <= *e)
        {
            continue;
        }

        let span = end.saturating_sub(start) + 1;
        if total_lines_emitted + span > BLOCK_TOTAL_LINE_CAP {
            return None;
        }

        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!("{path} [L{start}-L{end}] (match L{line_num}):\n"));
        for l in &raw_lines[start - 1..end] {
            out.push_str(l);
            out.push('\n');
        }
        total_lines_emitted += span;
        emitted_blocks.push(((*path).to_string(), start, end));
    }

    if emitted_blocks.is_empty() {
        None
    } else {
        if hits.len() > AUTO_BLOCK_MAX_MATCHES {
            out.push_str(&format!(
                "[trm: +{} more matches — pass --no-block for grouped list]\n",
                hits.len() - AUTO_BLOCK_MAX_MATCHES
            ));
        }
        Some(out)
    }
}

pub(crate) fn extract_query_key(args: &[String]) -> String {
    // First non-flag argument is usually the search pattern
    let mut skip_next = false;
    for a in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if matches!(
            a.as_str(),
            "-g" | "--glob"
                | "-t"
                | "--type"
                | "-T"
                | "--type-not"
                | "-C"
                | "-A"
                | "-B"
                | "-m"
                | "--max-count"
                | "-e"
                | "--regexp"
                | "-f"
                | "--file"
        ) {
            if a == "-e" || a == "--regexp" {
                continue;
            }
            skip_next = true;
            continue;
        }
        if a.starts_with('-') {
            continue;
        }
        return format!("rg:{a}");
    }
    "rg:<files>".to_string()
}

struct MatchLine<'a> {
    line_num: &'a str,
    sep: char, // ':' for match, '-' for context
    text: &'a str,
}

/// Flags whose output is not `path NUL line:text`, or whose NULs belong to the user.
fn has_other_row_form(args: &[String]) -> bool {
    let mut args = args.iter().take_while(|a| *a != "--").peekable();
    std::iter::from_fn(|| args.next().map(|a| (a, args.peek().copied()))).any(|(a, next)| {
        // Color codes sit between the path and the line number
        let color = match a.strip_prefix("--color") {
            Some("") => next.map(String::as_str),
            Some(value) => value.strip_prefix('='),
            None => None,
        };
        if color.is_some_and(|value| value != "never") {
            return true;
        }
        if let Some(long) = a.strip_prefix("--") {
            let name = long.split('=').next().unwrap_or(long);
            // Plain `--files`, `-l` and `--count` modes have their own handling
            return [
                "no-line-number",
                "heading",
                "pretty",
                "no-filename",
                "json",
                "null",
                "null-data",
                "field-match-separator",
                "field-context-separator",
                "type-list",
                "help",
                "version",
            ]
            .contains(&name);
        }
        // In a bundle such as `-iN`, letters stop where a flag takes the rest as its value
        a != "-l"
            && a != "-c"
            && a.strip_prefix('-').is_some_and(|bundle| {
                bundle
                    .chars()
                    .take_while(|c| !"ABCEMTdefgjmrt".contains(*c))
                    .any(|c| "NI0plch".contains(c))
            })
    })
}

/// Turn `path NUL 12:text` back into `path:12:text`, and context rows into `path-12-text`.
fn restore_separators(output: &[u8]) -> Vec<u8> {
    let mut native = Vec::with_capacity(output.len());
    for line in output.split_inclusive(|&b| b == b'\n') {
        let start = native.len();
        native.extend_from_slice(line);
        if let Some(nul) = line.iter().position(|&b| b == 0) {
            let after = &line[nul + 1..];
            let digits = after.iter().take_while(|b| b.is_ascii_digit()).count();
            // Without a line number and its separator, keep the NUL rather than guess
            if let Some(&separator @ (b':' | b'-')) = after.get(digits)
                && digits > 0
            {
                native[start + nul] = separator;
            }
        }
    }
    native
}

/// A `--null` row: path, line number, `:` for a match or `-` for context, text.
fn parse_rg_line(line: &str) -> Option<(&str, &str, char, &str)> {
    let (path, rest) = line.split_once('\0')?;
    let end = rest.find(|c: char| !c.is_ascii_digit())?;
    let separator = rest[end..].chars().next()?;
    (end > 0 && matches!(separator, ':' | '-'))
        .then(|| (path, &rest[..end], separator, &rest[end + 1..]))
}

/// `None` when no row can be grouped.
fn format_matches(
    raw: &str,
    max_total: usize,
    per_file: usize,
    max_chars: usize,
) -> Option<String> {
    let mut order: Vec<&str> = Vec::new();
    let mut groups: BTreeMap<&str, Vec<MatchLine<'_>>> = BTreeMap::new();
    let mut unparsed: Vec<&str> = Vec::new();

    for line in raw.lines() {
        if line == "--" || line.is_empty() {
            continue;
        }
        if let Some((path, num, sep, text)) = parse_rg_line(line) {
            if !groups.contains_key(path) {
                order.push(path);
            }
            groups.entry(path).or_default().push(MatchLine {
                line_num: num,
                sep,
                text,
            });
        } else {
            unparsed.push(line);
        }
    }

    if order.is_empty() {
        return None;
    }

    let mut out = String::with_capacity(raw.len().min(16_384));
    let mut shown_total: usize = 0;
    let mut overflow_files: Vec<(&str, usize)> = Vec::new();
    let mut overflow_matches: usize = 0;

    let stdin_only = order.len() == 1 && order[0] == "<stdin>";

    for path in order {
        let items = &groups[path];
        if shown_total >= max_total {
            overflow_files.push((path, items.len()));
            overflow_matches += items.len();
            continue;
        }

        let remaining_budget = max_total.saturating_sub(shown_total);
        let limit = per_file.min(remaining_budget);

        if stdin_only {
            let take = items.len().min(limit);
            for m in &items[..take] {
                let clean = truncate_clean(m.text, max_chars);
                out.push_str(m.line_num);
                out.push(m.sep);
                out.push(' ');
                out.push_str(&clean);
                out.push('\n');
            }
            if items.len() > take {
                let omitted = items.len() - take;
                out.push_str(&format!("… (+{omitted} more matches — pass --all)\n"));
            }
            shown_total += take;
            continue;
        }

        if items.len() == 1 {
            let m = &items[0];
            let clean = truncate_clean(m.text, max_chars);
            out.push_str(path);
            out.push(':');
            out.push_str(m.line_num);
            out.push_str(": ");
            out.push_str(&clean);
            out.push('\n');
            shown_total += 1;
        } else {
            out.push_str(path);
            out.push_str(" (");
            out.push_str(&items.len().to_string());
            out.push_str(")\n");
            let take = items.len().min(limit);
            for m in &items[..take] {
                let clean = truncate_clean(m.text, max_chars);
                out.push_str("  ");
                out.push_str(m.line_num);
                out.push(m.sep);
                out.push(' ');
                out.push_str(&clean);
                out.push('\n');
            }
            shown_total += take;
            if items.len() > take {
                let rem = items.len() - take;
                out.push_str(&format!("  … (+{rem} more)\n"));
            }
        }
    }

    if !overflow_files.is_empty() {
        let preview: Vec<String> = overflow_files
            .iter()
            .take(5)
            .map(|(p, c)| {
                let name = Path::new(p)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(p);
                format!("{name} ({c})")
            })
            .collect();
        let more_suffix = if overflow_files.len() > 5 {
            format!(", +{} more", overflow_files.len() - 5)
        } else {
            String::new()
        };
        out.push_str(&format!(
            "[trm: +{overflow_matches} more matches in {} files ({}{more_suffix}) — narrow path/pattern or pass --all]\n",
            overflow_files.len(),
            preview.join(", ")
        ));
    }

    for u in unparsed.into_iter().take(5) {
        out.push_str(u);
        out.push('\n');
    }

    Some(out)
}

fn format_files_list(raw: &str, show_all: bool) -> String {
    let files: Vec<&str> = raw.lines().filter(|l| !l.trim().is_empty()).collect();
    if files.len() <= 20 {
        return raw.to_string();
    }

    // Group by parent directory to eliminate repeated directory prefixes
    let mut by_dir: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for f in &files {
        let p = Path::new(f);
        let dir = p
            .parent()
            .map(|d| d.to_string_lossy().into_owned())
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| ".".to_string());
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| (*f).to_string());
        by_dir.entry(dir).or_default().push(name);
    }

    let max_files = if show_all {
        usize::MAX
    } else {
        DEFAULT_MAX_FILES_LIST
    };
    let mut out = String::new();
    let mut shown = 0usize;
    let mut hidden_files = 0usize;
    let mut hidden_dirs = 0usize;

    for (dir, names) in by_dir {
        if shown >= max_files {
            hidden_files += names.len();
            hidden_dirs += 1;
            continue;
        }
        let budget = max_files - shown;
        let take = names.len().min(budget);
        out.push_str(&dir);
        out.push_str("/ ");
        out.push_str(&names[..take].join(", "));
        if names.len() > take {
            let rem = names.len() - take;
            out.push_str(&format!(" (+{rem} more)"));
            hidden_files += rem;
        }
        out.push('\n');
        shown += take;
    }

    if hidden_files > 0 {
        out.push_str(&format!(
            "[trm: +{hidden_files} more files across {hidden_dirs} dirs — pass --all or narrow path]\n"
        ));
    }

    out
}

fn truncate_clean(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.len() <= max_chars {
        return trimmed.to_string();
    }
    let mut end = max_chars;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    let omitted = trimmed.len().saturating_sub(end);
    format!("{}… [+{omitted} chars]", &trimmed[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separators_are_restored_only_when_a_line_number_follows() {
        assert_eq!(
            restore_separators(b"a\x001-x\na\x002:y\n--\n"),
            b"a-1-x\na:2:y\n--\n"
        );
        // Nothing to read the separator from: the NUL stays rather than guessing
        for row in [&b"a\0\x1b[32m1-x\n"[..], b"a\0text\n", b"a\x0012\n"] {
            assert_eq!(restore_separators(row), row);
        }
    }

    #[test]
    fn shortens_grep_only_for_known_safe_flags() {
        let ok = |s: &str| is_shortenable_grep(s.split_whitespace());
        for safe in [
            "foo f",
            "-rniwxEFHIsv foo .",
            "-R -A 3 -B2 -rnC 4 foo .",
            "--include=*.rs --exclude=a --exclude-dir=t -r foo .",
        ] {
            assert!(ok(safe), "{safe}");
        }
        for exact in [
            "-o x f",
            "-c x f",
            "-rl x .",
            "-L x f",
            "-e -- -o f",
            "-- x f",
            "--line-buffered x f",
            "--count x f",
            "--include *.rs x f",
            "-z x f",
            "-f p f",
            "-m1 x f",
            "-A x f",
            "-5 x f",
        ] {
            assert!(!ok(exact), "{exact}");
        }
    }
}
