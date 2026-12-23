use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, BufReader, IsTerminal, Write};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

use crate::cli::SearchOptions;
use crate::config::{Config, ConfigSnapshot};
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
    // A config file can change what any option prints, so it means ripgrep as set up
    let configured = std::env::var_os("RIPGREP_CONFIG_PATH").is_some_and(|v| !v.is_empty());
    let Some(form) = rg_form(&opts.rg_args).filter(|_| !opts.raw && !configured) else {
        let why = if opts.raw {
            "--raw is set"
        } else if configured {
            "RIPGREP_CONFIG_PATH is set"
        } else {
            "trm does not shorten this search form"
        };
        warn_unapplied(opts, why, Unapplied::All);
        return run_native_rg(opts);
    };
    let files = form == RgForm::Files;
    if files {
        warn_unapplied(opts, "a file list has no such limit", Unapplied::All);
        if !io::stdout().is_terminal() {
            return run_native_rg(opts);
        }
    }

    let mut cmd = Command::new("rg");
    cmd.stdin(Stdio::inherit());
    cmd.arg("--color=never");
    // A NUL after each path: paths may contain `:12:` or `-2-` themselves
    cmd.arg("--null");
    if !files {
        cmd.args(["--no-heading", "--with-filename", "--line-number"]);
        // A lone NUL between context groups: part of a filename can read as `--`,
        // never as this
        cmd.arg("--context-separator=\\x00");
    }
    cmd.args(&opts.rg_args);

    let output = cmd.output().map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            RG_MISSING.to_string()
        } else {
            format!("failed to run rg: {e}")
        }
    })?;

    if !output.stderr.is_empty() {
        let _ = io::stderr().write_all(&output.stderr);
    }

    let code = i32::from(crate::output::exit_status(output.status));
    if output.stdout.is_empty() {
        return Ok(ExitCode::from(code as u8));
    }

    // What rg printed, without the NULs trm asked for
    let native = if files {
        let newline = |&b: &u8| if b == 0 { b'\n' } else { b };
        output.stdout.iter().map(newline).collect()
    } else {
        restore_separators(&output.stdout)
    };
    let raw_bytes = native.len();
    // Decoding would change a name or a line that is not UTF-8
    let text = std::str::from_utf8(&output.stdout).ok();

    // rg reads stdin directly. Compare its complete rows, including any we hid.
    let rows = text.filter(|_| !files).and_then(parse_rows);
    let has_stdin_rows = rows
        .as_ref()
        .is_some_and(|rows| rows.iter().any(|row| row.0 == "<stdin>"));
    let stdin_rows = (opts.log_stats && has_stdin_rows).then_some(output.stdout.as_slice());

    // `None` returns every captured row
    let mut search_tuning = 0;
    let mut search_config = None;
    let (rendered, eff_mode) = match (text, form) {
        (None, RgForm::Files) => (None, "raw"),
        (None, RgForm::Search { .. }) => {
            let why = "some text is not UTF-8, so every line is shown";
            warn_unapplied(opts, why, Unapplied::All);
            (None, "raw")
        }
        (Some(text), RgForm::Files) => match file_list(text) {
            Some(list) => {
                let formatted = format_files_list(&list, opts.all);
                if formatted.len() >= raw_bytes {
                    (None, "raw")
                } else {
                    (Some(formatted), if opts.all { "all" } else { "files" })
                }
            }
            None => (None, "raw"),
        },
        (Some(_), RgForm::Search { .. }) if rows.is_none() => {
            let why = "some lines are not match rows, so all are shown";
            warn_unapplied(opts, why, Unapplied::All);
            (None, "raw")
        }
        (Some(text), RgForm::Search { expand }) => {
            let snapshot = search_config.insert(ConfigSnapshot::load(opts.log_stats));
            let cfg = &snapshot.settings;
            let default_limits = !opts.all
                && opts.max_total.is_none()
                && opts.per_file.is_none()
                && opts.max_chars.is_none();
            let automatic_block = expand && opts.block.is_none() && default_limits;
            if opts.log_stats
                && automatic_block
                && text.lines().take(AUTO_BLOCK_MAX_MATCHES + 1).count() <= AUTO_BLOCK_MAX_MATCHES
                && rows.as_ref().is_some_and(|rows| {
                    !rows.is_empty()
                        && rows.iter().all(|(path, line, sep, _)| {
                            *path != "<stdin>"
                                && *sep == ':'
                                && line.parse::<usize>().is_ok_and(|n| n > 0)
                        })
                })
            {
                search_tuning |= telemetry::RG_AUTO_BLOCK_ELIGIBLE;
            }
            drop(rows);
            // Auto-expand to enclosing blocks when eligible, or when explicitly forced.
            let try_block = expand && opts.block.unwrap_or(automatic_block && cfg.rg_auto_block);
            let expanded = try_block
                .then(|| {
                    try_expand_blocks(
                        text,
                        opts.block == Some(true),
                        asks_for_order(&opts.rg_args),
                    )
                })
                .flatten();
            match expanded {
                Some(expanded) => {
                    // Only an explicit `--block` expands when a limit was given
                    warn_unapplied(
                        opts,
                        "--block takes precedence and shows whole blocks",
                        Unapplied::Limits,
                    );
                    (Some(expanded), "block")
                }
                None => {
                    let why = if expand {
                        "these matches have no block to show"
                    } else {
                        "-v, context and -m searches are not expanded; results are grouped"
                    };
                    warn_unapplied(opts, why, Unapplied::Block);
                    let (rendered, mode, tuning) =
                        format_grouped_or_raw(text, raw_bytes, has_stdin_rows, opts, cfg);
                    if default_limits {
                        search_tuning |= telemetry::RG_DEFAULT_LIMITS | tuning;
                    }
                    (rendered, mode)
                }
            }
        }
    };

    let bytes = rendered.as_ref().map_or(&native[..], |s| s.as_bytes());
    let out_bytes = bytes.len();
    crate::output::write(bytes)?;

    if opts.log_stats {
        let req_mode = if eff_mode == "block" && !opts.all {
            if opts.block == Some(true) {
                "block"
            } else {
                "auto-block"
            }
        } else {
            requested_search_mode(opts)
        };
        let total_lines = raw_str_line_count(&output.stdout);
        // `rg:block` intentionally adds enclosing context to save a follow-up `read` turn;
        // log neutral baseline (`out_bytes`) like `read:slice` so it neither inflates nor penalizes net%.
        let logged_raw = if eff_mode == "block" {
            out_bytes
        } else {
            raw_bytes
        };
        telemetry::SearchEvent {
            engine: "rg",
            args: &opts.rg_args,
            req_mode,
            eff_mode,
            total_lines,
            raw_bytes: logged_raw,
            out_bytes,
            search_tuning,
            config: search_config.as_ref(),
            stdin_rows,
        }
        .log();
    }

    Ok(ExitCode::from(code as u8))
}

const RG_MISSING: &str = "ripgrep ('rg') not found in PATH";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RgForm {
    /// Rows of `path:line:text`; `expand` when blocks may stand in for the matches
    Search { expand: bool },
    /// One path per record
    Files,
}

/// The searches trm can shorten: every option is known, together with what its value
/// is and what it does to the output. `None` means ripgrep runs as typed.
fn rg_form(args: &[String]) -> Option<RgForm> {
    // Switches and value options that only choose what is searched and matched
    const SHORT: &str = "niSswFxu.H";
    const SHORT_VALUE: &str = "egtT";
    const LONG: &[&str] = &[
        "line-number",
        "with-filename",
        "no-heading",
        "ignore-case",
        "smart-case",
        "case-sensitive",
        "word-regexp",
        "line-regexp",
        "fixed-strings",
        "unrestricted",
        "hidden",
        "no-ignore",
    ];
    const LONG_VALUE: &[&str] = &[
        "regexp", "glob", "iglob", "type", "type-not", "sort", "sortr", "color",
    ];
    // These leave the rows readable, but a block would hide what they asked for
    const GROUP_SHORT: &str = "v";
    const GROUP_SHORT_VALUE: &str = "mABC";
    const GROUP_LONG: &[&str] = &["invert-match"];
    const GROUP_LONG_VALUE: &[&str] = &["max-count", "after-context", "before-context", "context"];

    let (mut files, mut expand) = (false, true);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            break;
        }
        if let Some(long) = arg.strip_prefix("--") {
            let (name, value) = match long.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (long, None),
            };
            if LONG_VALUE.contains(&name) || GROUP_LONG_VALUE.contains(&name) {
                let value = match value {
                    Some(value) => value,
                    None => args.next()?,
                };
                // Color codes would sit between the path and the line number
                if name == "color" && value != "never" {
                    return None;
                }
                expand &= !GROUP_LONG_VALUE.contains(&name);
            } else if value.is_some() {
                return None;
            } else if matches!(name, "files" | "files-with-matches" | "files-without-match") {
                files = true;
            } else if GROUP_LONG.contains(&name) {
                expand = false;
            } else if !LONG.contains(&name) {
                return None;
            }
        } else if let Some(cluster) = arg.strip_prefix('-').filter(|c| !c.is_empty()) {
            for (at, letter) in cluster.char_indices() {
                if SHORT_VALUE.contains(letter) || GROUP_SHORT_VALUE.contains(letter) {
                    // The rest of the word is the value, or else the next argument
                    if at + letter.len_utf8() == cluster.len() {
                        args.next()?;
                    }
                    expand &= !GROUP_SHORT_VALUE.contains(letter);
                    break;
                }
                if letter == 'l' {
                    files = true;
                } else if GROUP_SHORT.contains(letter) {
                    expand = false;
                } else if !SHORT.contains(letter) {
                    return None;
                }
            }
        }
    }
    Some(if files {
        RgForm::Files
    } else {
        RgForm::Search { expand }
    })
}

/// Which of the trm options that were given a run does not honor.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Unapplied {
    All,
    Block,
    Limits,
}

/// One line on stderr naming them, or nothing if none was given.
fn warn_unapplied(opts: &SearchOptions, why: &str, which: Unapplied) {
    let block = which != Unapplied::Limits && opts.block == Some(true);
    let limit = |set: bool, name| (set && which != Unapplied::Block).then_some(name);
    let named: Vec<&str> = [
        block.then_some("--block"),
        limit(opts.max_total.is_some(), "--max"),
        limit(opts.per_file.is_some(), "--per-file"),
        limit(opts.max_chars.is_some(), "--max-chars"),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !named.is_empty() {
        eprintln!("trm rg: {} not applied: {why}", named.join(", "));
    }
}

/// Become ripgrep: its own arguments, bytes, exit status and terminal.
fn run_native_rg(opts: &SearchOptions) -> Result<ExitCode, String> {
    if opts.log_stats {
        // Sizes are unknown: rg writes straight to our stdout
        let req_mode = requested_search_mode(opts);
        telemetry::SearchEvent {
            engine: "rg",
            args: &opts.rg_args,
            req_mode,
            eff_mode: "raw",
            total_lines: 0,
            raw_bytes: 0,
            out_bytes: 0,
            search_tuning: 0,
            config: None,
            stdin_rows: None,
        }
        .log();
    }
    let mut cmd = Command::new("rg");
    cmd.args(&opts.rg_args);
    crate::output::exec_native(cmd).map_err(|e| {
        if e == "'rg' not found in PATH" {
            RG_MISSING.to_string()
        } else {
            e
        }
    })
}

/// `path NUL path NUL` as lines, or `None` if a path cannot be one line.
fn file_list(records: &str) -> Option<String> {
    let paths = records.strip_suffix('\0')?;
    let mut list = String::with_capacity(records.len());
    for path in paths.split('\0') {
        if path.is_empty() || path.contains('\n') {
            return None;
        }
        list.push_str(path);
        list.push('\n');
    }
    Some(list)
}

fn requested_search_mode(opts: &SearchOptions) -> &'static str {
    if opts.raw {
        "raw"
    } else if opts.all {
        "all"
    } else {
        "auto"
    }
}

/// grep's flags, pattern syntax and file selection differ from ripgrep's, so run the
/// real tool. Its output may feed a script, so it is intercepted and cut only when a limit
/// is asked for and every flag is known to be safe to shorten.
fn run_grep(opts: &SearchOptions) -> Result<ExitCode, String> {
    let req_mode = requested_search_mode(opts);
    let log = |eff_mode: &str, lines: usize, raw_bytes: usize, out_bytes: usize| {
        if opts.log_stats {
            telemetry::SearchEvent {
                engine: "grep",
                args: &opts.rg_args,
                req_mode,
                eff_mode,
                total_lines: lines,
                raw_bytes,
                out_bytes,
                search_tuning: 0,
                config: None,
                stdin_rows: None,
            }
            .log();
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

    // grep uses 1 for "no match" and 2 for an error: death by signal reports 128 and more
    Ok(ExitCode::from(crate::output::exit_status(status)))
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
        // Short, binary and non-UTF-8 lines keep their original bytes: a cut would show
        // U+FFFD where the file has other bytes, and an edit copied from it would not match
        let cut = (text.len() > max_chars && !text.contains(&0))
            .then(|| std::str::from_utf8(text).ok())
            .flatten()
            .and_then(|text| crate::style::truncate_chars(text.trim(), max_chars))
            .map(|cut| cut + "\n")
            .filter(|cut| cut.len() < line.len());
        let shown = cut.as_ref().map_or(&line[..], |cut| cut.as_bytes());
        crate::output::write_flush(shown)?;
        out_bytes += shown.len();
    }
    let omitted = lines.saturating_sub(max_total);
    if omitted > 0 {
        let notice = format!("[trm: +{omitted} more lines over the --max total — pass --all]\n");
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

/// Minimum byte reduction required to reformat intact (uncapped, unshortened)
/// `rg` output into grouped layout instead of passing raw rows through.
const MIN_INTACT_GROUP_SAVINGS: usize = 32;

fn format_grouped_or_raw(
    raw_str: &str,
    raw_bytes: usize,
    has_stdin_rows: bool,
    opts: &SearchOptions,
    cfg: &Config,
) -> (Option<String>, &'static str, u8) {
    let max_total = if opts.all {
        usize::MAX
    } else {
        opts.max_total.unwrap_or(cfg.rg_max_total)
    };
    // The default limit per file must not hide matches that `--max N` asked for
    let lifted = opts.max_total.is_some() && cfg.rg_per_file == Config::default().rg_per_file;
    let per_file = if opts.all || (opts.per_file.is_none() && lifted) {
        usize::MAX
    } else {
        opts.per_file.unwrap_or(cfg.rg_per_file)
    };
    let max_chars = opts.max_chars.unwrap_or(cfg.rg_max_chars);
    let keep_order = asks_for_order(&opts.rg_args);
    let formatted = format_matches(
        raw_str,
        max_total,
        per_file,
        max_chars,
        opts.per_file.is_some(),
        keep_order,
    );
    // A limit that was asked for holds even where cutting makes the output longer
    let asked = opts.max_total.is_some() || opts.per_file.is_some() || opts.max_chars.is_some();
    let cuts = asked
        && !opts.all
        && formatted.as_ref().map(|(text, _)| text)
            != format_matches(
                raw_str,
                usize::MAX,
                usize::MAX,
                usize::MAX,
                false,
                keep_order,
            )
            .as_ref()
            .map(|(text, _)| text);
    match formatted {
        Some((formatted, tuning))
            if cuts
                || if !has_stdin_rows && tuning & telemetry::RG_COMPLETE_ROWS != 0 {
                    raw_bytes.saturating_sub(formatted.len()) >= MIN_INTACT_GROUP_SAVINGS
                } else {
                    formatted.len() < raw_bytes
                } =>
        {
            (
                Some(formatted),
                if opts.all { "all" } else { "grouped" },
                tuning,
            )
        }
        _ => (None, "raw", 0),
    }
}

/// When a search is laser-focused (1..=3 hits, or `--block` forced), expand each hit to its
/// enclosing function/method block (or ±8 raw lines) so the agent can edit in 1 tool call.
/// Like grouped output, the hits opened are the first by path unless `keep_order`.
fn try_expand_blocks(raw: &str, forced: bool, keep_order: bool) -> Option<String> {
    let mut hits: Vec<(&str, usize, &str)> = Vec::new();
    for (path, num, separator, text) in parse_rows(raw)? {
        // Never open ripgrep's stdin label as a local file.
        if path == "<stdin>" {
            return None;
        }
        if separator == ':' {
            hits.push((path, num.parse().ok()?, text));
        }
    }
    if hits.is_empty() {
        return None;
    }
    if !keep_order {
        // Stable: hits in one file stay in line order
        hits.sort_by_key(|hit| hit.0);
    }
    if !forced && hits.len() > AUTO_BLOCK_MAX_MATCHES {
        return None;
    }

    let mut out = String::new();
    let mut emitted_blocks: Vec<(String, usize, usize)> = Vec::new();
    let mut total_lines_emitted = 0usize;

    for (path, line_num, captured) in hits.iter().take(AUTO_BLOCK_MAX_MATCHES) {
        let Ok(content) = fs::read_to_string(path) else {
            return None;
        };
        let raw_lines = crate::read::split_lines_preserving_cr(&content);
        // A file can change after rg exits, even without changing its line count.
        if raw_lines.get(line_num.checked_sub(1)?) != Some(captured) {
            return None;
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

struct MatchLine<'a> {
    line_num: &'a str,
    sep: char, // ':' for match, '-' for context
    text: &'a str,
}

/// Turn `path NUL 12:text` back into `path:12:text`, context rows into `path-12-text`,
/// and a lone NUL into `--`.
fn restore_separators(output: &[u8]) -> Vec<u8> {
    let mut native = Vec::with_capacity(output.len());
    for line in output.split_inclusive(|&b| b == b'\n') {
        let start = native.len();
        native.extend_from_slice(line);
        // The separator trm asked for between context groups
        if line == b"\0\n" {
            native.truncate(start);
            native.extend_from_slice(b"--\n");
            continue;
        }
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

type Row<'a> = (&'a str, &'a str, char, &'a str);

/// Every match and context row, or `None` if any line is something else.
fn parse_rows(raw: &str) -> Option<Vec<Row<'_>>> {
    // Only `\n` ends a row: a carriage return belongs to the text
    raw.split_terminator('\n')
        .filter(|line| *line != "\0")
        .map(|line| parse_rg_line(line).filter(|row| !row.0.is_empty()))
        .collect()
}

/// Keep the closest context lines, breaking ties in source order. Only needed
/// when at least one, but not all, context lines fit alongside the matches.
fn trim_context(items: &mut Vec<MatchLine<'_>>, limit: usize) -> Option<()> {
    let mut ranks = Vec::with_capacity(items.len());
    let mut previous = None;
    for (i, row) in items.iter().enumerate() {
        let line = row.line_num.parse::<usize>().ok()?;
        if row.sep == ':' {
            previous = Some(line);
        }
        ranks.push((previous.map_or(usize::MAX, |n| line.abs_diff(n)), i));
    }
    let mut next = None;
    for (row, (distance, _)) in items.iter().zip(&mut ranks).rev() {
        let line = row.line_num.parse::<usize>().ok()?;
        if row.sep == ':' {
            next = Some(line);
        }
        if let Some(n) = next {
            *distance = (*distance).min(line.abs_diff(n));
        }
    }
    let (keep, _, _) = ranks.select_nth_unstable(limit);
    keep.sort_unstable_by_key(|&(_, i)| i);
    // Each source index is at least its destination, so later picks stay intact.
    for (dest, &(_, src)) in keep.iter().enumerate() {
        items.swap(dest, src);
    }
    items.truncate(limit);
    Some(())
}

fn omitted_rows(matches: usize, context: usize) -> String {
    let lines = if context == 1 { "line" } else { "lines" };
    match (matches, context) {
        (0, n) => format!("{n} context {lines}"),
        (n, 0) => format!("{n} more matches"),
        (m, c) => {
            let hits = if m == 1 { "match" } else { "matches" };
            format!("{} rows ({m} {hits}, {c} context {lines})", m + c)
        }
    }
}

/// Whether the search asks rg for a file order (`--sort`, `--sortr`), which trm then keeps.
/// A pattern that looks like one only keeps rg's order, as before.
fn asks_for_order(args: &[String]) -> bool {
    args.iter().any(|arg| arg.starts_with("--sort"))
}

/// `None` unless every row is understood and at least one is a row. Files are listed by
/// path, so a repeated search shows, and cuts, the same files; parallel rg prints them in
/// the order they finish. `keep_order` keeps rg's order when it was asked for one.
fn format_matches(
    raw: &str,
    max_total: usize,
    per_file: usize,
    max_chars: usize,
    explicit_per_file: bool,
    keep_order: bool,
) -> Option<(String, u8)> {
    let mut order: Vec<&str> = Vec::new();
    let mut groups: BTreeMap<&str, (usize, Vec<MatchLine<'_>>)> = BTreeMap::new();

    for (path, num, sep, text) in parse_rows(raw)? {
        let (matches, items) = groups.entry(path).or_default();
        if items.is_empty() {
            order.push(path);
        }
        *matches += usize::from(sep == ':');
        items.push(MatchLine {
            line_num: num,
            sep,
            text,
        });
    }

    if order.is_empty() {
        return None;
    }
    if !keep_order {
        order.sort_unstable();
    }

    let mut out = String::with_capacity(raw.len().min(16_384));
    let mut shown_total: usize = 0;
    let mut cap_hits = 0;
    let mut shortened = false;
    let mut truncate_clean = |s: &str| {
        let trimmed = s.trim();
        if let Some(line) = crate::style::truncate_chars(trimmed, max_chars) {
            shortened = true;
            line
        } else {
            trimmed.to_string()
        }
    };
    let mut overflow_files: Vec<(&str, usize)> = Vec::new();
    let mut overflow_matches: usize = 0;
    let mut overflow_context = 0;

    let stdin_only = order.len() == 1 && order[0] == "<stdin>";
    let per_file = if order.len() == 1
        && !explicit_per_file
        && (stdin_only || per_file == Config::default().rg_per_file)
    {
        usize::MAX
    } else {
        per_file
    };

    // Context in an early file must not displace a match in a later file.
    let reserved: usize = groups
        .values()
        .map(|&(matches, _)| matches.min(per_file))
        .sum();
    let mut context_left = max_total.saturating_sub(reserved);

    for path in order {
        let (matches, mut items) = groups.remove(path)?;
        let count = items.len();
        if shown_total >= max_total {
            cap_hits |= telemetry::RG_TOTAL_CAP_HIT;
            overflow_files.push((path, count));
            overflow_matches += matches;
            overflow_context += count - matches;
            continue;
        }

        let remaining_budget = (max_total - shown_total).min(matches.saturating_add(context_left));
        let limit = per_file.min(remaining_budget);
        let cap = if per_file <= remaining_budget {
            "per-file"
        } else {
            "total"
        };

        let binding_caps = match per_file.cmp(&remaining_budget) {
            std::cmp::Ordering::Less => telemetry::RG_PER_FILE_CAP_HIT,
            std::cmp::Ordering::Greater => telemetry::RG_TOTAL_CAP_HIT,
            std::cmp::Ordering::Equal => {
                telemetry::RG_PER_FILE_CAP_HIT | telemetry::RG_TOTAL_CAP_HIT
            }
        };

        let take = count.min(limit);
        let shown_context = take.saturating_sub(matches);
        context_left -= shown_context;
        shown_total += take;
        if count > take {
            cap_hits |= binding_caps;
            if shown_context > 0 {
                trim_context(&mut items, take)?;
            } else if count > matches {
                items.retain(|m| m.sep == ':');
            }
        }

        if !stdin_only && count == 1 && take == 1 {
            let m = &items[0];
            out.push_str(&format!(
                "{path}:{}: {}\n",
                m.line_num,
                truncate_clean(m.text)
            ));
            continue;
        }
        let indent = if stdin_only { "" } else { "  " };
        if !stdin_only {
            out.push_str(&format!("{path} ({count})\n"));
        }
        for m in &items[..take] {
            out.push_str(indent);
            out.push_str(m.line_num);
            out.push(m.sep);
            out.push(' ');
            out.push_str(&truncate_clean(m.text));
            out.push('\n');
        }
        if count > take {
            let omitted = if !stdin_only && matches == count {
                format!("{} more", count - take)
            } else {
                omitted_rows(
                    matches.saturating_sub(take),
                    count - matches - shown_context,
                )
            };
            let hint = if stdin_only { " — pass --all" } else { "" };
            out.push_str(&format!(
                "{indent}… (+{omitted} over the {cap} limit{hint})\n"
            ));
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
        let omitted = omitted_rows(overflow_matches, overflow_context);
        out.push_str(&format!(
            "[trm: +{omitted} over the total limit in {} files ({}{more_suffix}) — narrow path/pattern or pass --all]\n",
            overflow_files.len(),
            preview.join(", ")
        ));
    }

    let tuning = if cap_hits == 0 && !shortened {
        telemetry::RG_COMPLETE_ROWS
    } else {
        cap_hits
    };
    Some((out, tuning))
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
        out.push_str(&crate::fs_cmd::quote_name(&dir));
        out.push_str("/ ");
        let shown_names: Vec<String> = names[..take]
            .iter()
            .map(|n| crate::fs_cmd::quote_name(n))
            .collect();
        out.push_str(&shown_names.join(", "));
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
    fn files_are_listed_by_path_unless_rg_was_asked_for_an_order() {
        // Parallel rg prints files in whatever order they finish
        let rows = "src/b.rs\x001:needle\nsrc/a.rs\x007:needle\nlib/c.rs\x002:needle\n";
        let (text, _) = format_matches(rows, 50, 6, 180, false, false).unwrap();
        let a = text.find("src/a.rs").unwrap();
        assert!(
            text.find("lib/c.rs").unwrap() < a && a < text.find("src/b.rs").unwrap(),
            "{text}"
        );
        // The same files make the cut on every run
        let (capped, _) = format_matches(rows, 1, 6, 180, false, false).unwrap();
        assert!(capped.starts_with("lib/c.rs"), "{capped}");
        let (kept, _) = format_matches(rows, 50, 6, 180, false, true).unwrap();
        assert!(kept.starts_with("src/b.rs"), "{kept}");

        assert!(asks_for_order(&["--sort".into(), "path".into()]));
        assert!(asks_for_order(&["--sortr=modified".into()]));
        assert!(!asks_for_order(&["-n".into(), "needle".into()]));
    }

    #[test]
    fn blocks_open_the_same_hits_on_every_run() {
        let dir = std::env::temp_dir().join(format!("trm_block_order_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut rows = String::new();
        for name in ["d", "b", "c", "a"] {
            let path = dir.join(format!("{name}.rs"));
            fs::write(&path, "fn f() {\n    needle();\n}\n").unwrap();
            rows.push_str(&format!("{}\x002:    needle();\n", path.display()));
        }
        let file = |name: &str| dir.join(format!("{name}.rs")).display().to_string();
        let heads = |out: &str| -> Vec<String> {
            out.lines()
                .filter_map(|l| l.split_once(" [L").map(|(path, _)| path.to_string()))
                .collect()
        };
        // Parallel rg printed d, b, c, a: the first three by path are opened
        let out = try_expand_blocks(&rows, true, false).unwrap();
        assert_eq!(heads(&out), [file("a"), file("b"), file("c")], "{out}");
        assert!(out.contains("+1 more matches"), "{out}");
        let kept = try_expand_blocks(&rows, true, true).unwrap();
        assert_eq!(heads(&kept), [file("d"), file("b"), file("c")], "{kept}");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn one_unexpected_row_among_matches_stops_grouping() {
        let rows = "a\x001:needle\na\x002-context\n\x00\nb\x009:needle\n";
        assert!(format_matches(rows, 50, 6, 180, false, false).is_some());
        for odd in [
            "a: binary file matches",
            "",
            "--",
            "a\x00x:1",
            "\x001:no path",
            "a\x001;x",
        ] {
            let mixed = format!("{rows}{odd}\nc\x003:needle\n");
            assert!(
                format_matches(&mixed, 50, 6, 180, false, false).is_none(),
                "{odd:?}"
            );
            assert!(try_expand_blocks(&mixed, true, false).is_none(), "{odd:?}");
        }
    }

    #[test]
    fn context_limits_preserve_order_and_count_omissions_by_kind() {
        let rows =
            "<stdin>\x001-before\n<stdin>\x002:first\n<stdin>\x003-after\n<stdin>\x004:second\n";
        let (out, caps) = format_matches(rows, 1, 6, 180, false, false).unwrap();
        assert_eq!(caps, telemetry::RG_TOTAL_CAP_HIT);
        assert!(
            out.starts_with("2: first\n… (+3 rows (1 match, 2 context lines)"),
            "{out}"
        );
        let (out, _) = format_matches(rows, 3, 6, 180, false, false).unwrap();
        assert!(
            out.starts_with("1- before\n2: first\n4: second\n… (+1 context line "),
            "{out}"
        );

        let files = "a\x001:first\na\x002-after\nb\x001-before\nb\x002:second\n";
        let (out, _) = format_matches(files, 1, 6, 180, false, false).unwrap();
        assert!(
            out.contains("+2 rows (1 match, 1 context line) over the total limit"),
            "{out}"
        );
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
