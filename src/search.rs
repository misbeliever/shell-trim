use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::io::{self, BufRead, BufReader, IsTerminal, Read, Write};
use std::os::unix::ffi::OsStrExt;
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
const BLOCK_TOTAL_KB_CAP: usize = 12;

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
    let files = form.files;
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
        // rg names files only where it would for these arguments
        cmd.args(["--no-heading", "--line-number"]);
        // A lone NUL between context groups: part of a filename can read as `--`,
        // never as this
        cmd.arg("--context-separator=\\x00");
    }
    cmd.args(&opts.rg_args);

    let output = crate::child::output(&mut cmd).map_err(|e| {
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
    let (mut native, number_bytes) = if files {
        let newline = |&b: &u8| if b == 0 { b'\n' } else { b };
        (output.stdout.iter().map(newline).collect(), 0)
    } else {
        restore_separators(&output.stdout)
    };
    // Decoding would change a name or a line that is not UTF-8
    let text = std::str::from_utf8(&output.stdout).ok();

    // rg reads stdin directly. Compare its complete rows, including any we hid.
    let only = form.only_path();
    let rows = text
        .filter(|_| !files)
        .and_then(|text| parse_rows(text, only))
        // Rows without a name can be a name with a newline and rg's message about that file:
        // rg names every file of a folder
        .filter(|rows| {
            let message = |path: &&str| {
                Path::new(path).is_dir()
                    || path.contains('\n')
                        && text.is_some_and(|text| text.starts_with(&format!("{path}: ")))
            };
            rows.iter().all(|row| row.named) || !form.paths.iter().any(message)
        });
    let terminal = io::stdout().is_terminal();
    if terminal
        && form.heading
        && !files
        && let Some(headed) = terminal_layout(&output.stdout, form.in_order())
    {
        native = headed;
    }
    let raw_bytes = native.len();
    // On a terminal rg numbers lines on its own, but not for standard input alone
    let numbered = form.numbered
        || terminal
            && !(matches!(form.paths[..], [] | ["-"])
                && rows
                    .as_ref()
                    .is_some_and(|rows| rows.iter().all(|row| row.path == "<stdin>")));
    let has_stdin_rows = rows
        .as_ref()
        .is_some_and(|rows| rows.iter().any(|row| row.path == "<stdin>"));
    let stdin_rows = (opts.log_stats && has_stdin_rows).then_some(output.stdout.as_slice());

    // `None` returns every captured row
    let mut search_tuning = 0;
    let mut search_config = None;
    let (rendered, eff_mode) = match (text, files) {
        (None, true) => (None, "raw"),
        (None, false) => {
            let why = "some text is not UTF-8, so every line is shown";
            warn_unapplied(opts, why, Unapplied::All);
            (None, "raw")
        }
        (Some(text), true) => match file_list(text) {
            Some(list) => {
                let formatted = format_files_list(&list, opts.all, form.sorted);
                if formatted.len() >= raw_bytes {
                    (None, "raw")
                } else {
                    (Some(formatted), if opts.all { "all" } else { "files" })
                }
            }
            None => (None, "raw"),
        },
        (Some(_), false) if rows.is_none() => {
            let why = "some lines are not match rows, so all are shown";
            warn_unapplied(opts, why, Unapplied::All);
            (None, "raw")
        }
        (Some(text), false) => {
            let expand = form.expand;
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
                        && rows.iter().all(|row| {
                            row.path != "<stdin>"
                                && row.sep == ':'
                                && row.num.parse::<usize>().is_ok_and(|n| n > 0)
                        })
                })
            {
                search_tuning |= telemetry::RG_AUTO_BLOCK_ELIGIBLE;
            }
            drop(rows);
            // Auto-expand to enclosing blocks when eligible, or when explicitly forced.
            let try_block = expand && opts.block.unwrap_or(automatic_block && cfg.rg_auto_block);
            let expanded = try_block
                .then(|| try_expand_blocks(text, only, opts.block == Some(true), form.sorted));
            match expanded {
                Some(Ok(expanded)) => {
                    // Only an explicit `--block` expands when a limit was given
                    warn_unapplied(
                        opts,
                        "--block takes precedence and shows whole blocks",
                        Unapplied::Limits,
                    );
                    (Some(expanded), "block")
                }
                rows_only => {
                    let why = match &rows_only {
                        Some(Err(why)) => why,
                        _ => "-v, context and -m searches are not expanded; results are grouped",
                    };
                    warn_unapplied(opts, why, Unapplied::Block);
                    let (rendered, mode, tuning) =
                        format_grouped_or_raw(text, &form, raw_bytes, has_stdin_rows, opts, cfg);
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
        } else if numbered {
            raw_bytes
        } else {
            // Line numbers that were not asked for are trm's own cost
            raw_bytes - number_bytes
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

/// What the arguments of a search trm understands ask for.
struct RgForm<'a> {
    /// Print one path per record, not rows
    files: bool,
    /// Blocks may stand in for the matches
    expand: bool,
    /// Line numbers were asked for
    numbered: bool,
    /// On a terminal rg prints a file's name above its rows
    heading: bool,
    /// The files are sorted
    sorted: bool,
    paths: Vec<&'a str>,
    patterns: Vec<&'a str>,
    /// How the patterns are read: `-i`, `-S`, `-s`, `-w` and `-F`, as short options in order
    reading: Vec<char>,
}

impl<'a> RgForm<'a> {
    /// What rows without a file name came from: rg prints none for one file or stdin.
    fn only_path(&self) -> &'a str {
        match self.paths[..] {
            [path] if path != "-" => path,
            _ => "<stdin>",
        }
    }

    /// Whether rg searches one file after another, as it does to sort them.
    fn in_order(&self) -> bool {
        self.sorted || std::thread::available_parallelism().is_ok_and(|n| n.get() == 1)
    }

    /// The byte where the first match in each line begins, if that can be told.
    ///
    /// The search itself cannot ask rg for this: rg then looks for every match in a line,
    /// which takes `x.*y|z` minutes in a minified file. Here a match goes on to the end of
    /// its line, so there is one. Where that cannot be asked, as inside `-w`, lines are left
    /// out once the time they may take, the square of their length, is used up.
    fn first_matches(&self, lines: &[&str]) -> Vec<Option<usize>> {
        // One line of 11 KB, or 50 of 1.6 KB: about 60 ms at worst
        let mut budget: usize = 128 * 1024 * 1024;
        let mut found = vec![None; lines.len()];
        let reads = |option| self.reading.contains(&option);
        let whole = !reads('F') && !reads('w') && self.patterns.iter().all(|p| closes_only_own(p));
        let repeats = |pattern: &&str| pattern.contains(['*', '+', '{']);
        let slow = !whole && !reads('F') && self.patterns.iter().any(repeats);

        let mut command = Command::new("rg");
        command.args(["--color=never", "--no-heading", "--no-filename"]);
        // Only the position is read, so leave the text out
        command.args(["--line-number", "--column", "--text", "--max-columns=1"]);
        command.args(self.reading.iter().map(|option| format!("-{option}")));
        for pattern in &self.patterns {
            command.arg(if whole {
                format!("--regexp=(?:{pattern}).*")
            } else {
                format!("--regexp={pattern}")
            });
        }
        command.arg("-");
        // An empty first line: rg would take a byte-order mark at the very start as its own
        let mut input = String::from("\n");
        for line in lines {
            let cost = if slow {
                line.len().saturating_mul(line.len())
            } else {
                0
            };
            if let Some(left) = budget.checked_sub(cost) {
                budget = left;
                input.push_str(line);
            }
            input.push('\n');
        }
        let stdout = output_for(&mut command, &input).unwrap_or_default();
        for row in String::from_utf8_lossy(&stdout).lines() {
            let mut numbers = row.split(':').map(|n| n.parse::<usize>().ok());
            if let (Some(Some(line)), Some(Some(column))) = (numbers.next(), numbers.next())
                && let Some(at) = line.checked_sub(2).and_then(|line| found.get_mut(line))
            {
                *at = column.checked_sub(1);
            }
        }
        found
    }
}

/// What a command prints that gets `input` on standard input, or `None` if it does not start.
fn output_for(command: &mut Command, input: &str) -> Option<Vec<u8>> {
    command.stdin(Stdio::piped());
    command.stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = command.spawn().ok()?;
    let stdin = child.stdin.take();
    let output = std::thread::scope(|scope| {
        scope.spawn(|| stdin.map(|mut stdin| stdin.write_all(input.as_bytes())));
        child.wait_with_output()
    });
    output.ok().map(|output| output.stdout)
}

/// Whether a pattern can stand inside `(?:…)`. rg puts it in a group too, so it also takes
/// `a)|(b`, which closes that one. `[)]` counts as such, which only limits the time.
fn closes_only_own(pattern: &str) -> bool {
    let (mut depth, mut chars) = (0, pattern.chars());
    while let Some(c) = chars.next() {
        match c {
            '\\' => _ = chars.next(),
            '(' => depth += 1,
            ')' if depth == 0 => return false,
            ')' => depth -= 1,
            _ => {}
        }
    }
    true
}

/// The same for `grep -E`, where a backslash means nothing inside `[…]`.
fn closes_only_own_in_grep(pattern: &str) -> bool {
    let (mut kept, mut rest) = (String::new(), pattern);
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        if c == '\\' {
            rest = rest.chars().next().map_or("", |c| &rest[c.len_utf8()..]);
        } else if c == '[' {
            rest = rest.strip_prefix('^').unwrap_or(rest);
            // A `]` that comes first is one of the characters
            rest = rest.strip_prefix(']').unwrap_or(rest);
            while let Some(at) = rest.find([']', '[']) {
                let (found, after) = rest[at..].split_at(1);
                // `[:alpha:]`, `[.x.]` or `[=x=]`
                let mark = after.chars().next().filter(|c| ":.=".contains(*c));
                let class = mark.filter(|_| found == "[").and_then(|mark| {
                    let inner = &after[1..];
                    inner.find(&format!("{mark}]")).map(|end| &inner[end + 2..])
                });
                rest = class.unwrap_or(after);
                if found == "]" {
                    break;
                }
            }
        } else {
            kept.push(c);
        }
    }
    closes_only_own(&kept)
}

/// Whether `trm rg` shortens this search for an agent, which reads a list of files as `rg`
/// prints it. `false` for an option of trm's own, which `rg` does not know.
pub(crate) fn shortens_rg(args: &[String]) -> bool {
    rg_form(args).is_some_and(|form| !form.files && !form.patterns.is_empty())
}

/// The searches trm can shorten: every option is known, together with what its value
/// is and what it does to the output. `None` means ripgrep runs as typed.
fn rg_form(args: &[String]) -> Option<RgForm<'_>> {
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

    let (mut files, mut expand, mut numbered, mut heading) = (false, true, false, true);
    let mut sorted = false;
    // The first word is the pattern, unless an option gives one
    let (mut words, mut patterns, mut reading) = (Vec::new(), Vec::new(), Vec::new());
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            words.extend(args.map(String::as_str));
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
                // The last one counts
                if name.starts_with("sort") {
                    sorted = value != "none";
                }
                if name == "regexp" {
                    patterns.push(value);
                }
            } else if value.is_some() {
                return None;
            } else if matches!(name, "files" | "files-with-matches" | "files-without-match") {
                files = true;
            } else if GROUP_LONG.contains(&name) {
                expand = false;
            } else if !LONG.contains(&name) {
                return None;
            }
            numbered |= name == "line-number";
            heading &= name != "no-heading";
            reading.extend(match name {
                "ignore-case" => Some('i'),
                "smart-case" => Some('S'),
                "case-sensitive" => Some('s'),
                "word-regexp" => Some('w'),
                "fixed-strings" => Some('F'),
                _ => None,
            });
        } else if let Some(cluster) = arg.strip_prefix('-').filter(|c| !c.is_empty()) {
            for (at, letter) in cluster.char_indices() {
                if SHORT_VALUE.contains(letter) || GROUP_SHORT_VALUE.contains(letter) {
                    // The rest of the word is the value, or else the next argument
                    let value = match &cluster[at + letter.len_utf8()..] {
                        "" => args.next()?,
                        // rg takes `-e=x` as `x`
                        rest => rest.strip_prefix('=').unwrap_or(rest),
                    };
                    expand &= !GROUP_SHORT_VALUE.contains(letter);
                    if letter == 'e' {
                        patterns.push(value);
                    }
                    break;
                }
                numbered |= letter == 'n';
                if "iSswF".contains(letter) {
                    reading.push(letter);
                }
                if letter == 'l' {
                    files = true;
                } else if GROUP_SHORT.contains(letter) {
                    expand = false;
                } else if !SHORT.contains(letter) {
                    return None;
                }
            }
        } else {
            words.push(arg);
        }
    }
    if patterns.is_empty() && !words.is_empty() {
        patterns.push(words.remove(0));
    }
    Some(RgForm {
        files,
        expand,
        numbered,
        heading,
        sorted,
        paths: words,
        patterns,
        reading,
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

/// Whether `trm grep` cuts the output of this search.
pub(crate) fn limits_grep(opts: &SearchOptions) -> bool {
    (opts.max_total.is_some() || opts.max_chars.is_some())
        && !opts.raw
        && !opts.all
        && is_shortenable_grep(opts.rg_args.iter().map(String::as_str))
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
    if !limits_grep(opts) {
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
    let mut child = crate::child::Running::start(&mut cmd, false)
        .map_err(|e| crate::wrap::run_error("grep", e))?;
    let sizes = stream_capped(
        // As much as a pipe holds
        BufReader::with_capacity(64 * 1024, &mut child),
        &GrepRows::read(opts.rg_args.iter().map(String::as_str)),
        opts.max_total.unwrap_or(usize::MAX),
        opts.max_chars.unwrap_or(usize::MAX),
    );
    if sizes.is_err() {
        child.kill();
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

/// Print lines as they arrive, so a search that times out still shows its matches.
/// Returns (input lines, input bytes, output bytes).
fn stream_capped(
    mut input: BufReader<impl Read>,
    rows: &GrepRows<'_>,
    max_total: usize,
    max_chars: usize,
) -> Result<(usize, usize, usize), String> {
    let (mut lines, mut raw_bytes, mut out_bytes) = (0usize, 0usize, 0usize);
    loop {
        // All that is there, so that grep is asked for the matches in many lines at once
        let (mut batch, before) = (Vec::new(), lines);
        while lines == before || input.buffer().contains(&b'\n') {
            let mut line = Vec::new();
            let read = input
                .read_until(b'\n', &mut line)
                .map_err(|e| format!("failed to read grep output: {e}"))?;
            if read == 0 {
                break;
            }
            lines += 1;
            raw_bytes += read;
            if lines <= max_total {
                batch.push(line);
            }
        }
        if lines == before {
            break;
        }
        // Short, binary and non-UTF-8 lines keep their original bytes: a cut would show
        // U+FFFD where the file has other bytes, and an edit copied from it would not match
        let texts: Vec<_> = batch
            .iter()
            .map(|line| {
                let text = line.strip_suffix(b"\n").unwrap_or(line);
                let long = text.len() > max_chars && !text.contains(&0);
                long.then(|| std::str::from_utf8(text).ok()).flatten()
            })
            .collect();
        for (line, cut) in batch.iter().zip(rows.cut(&texts, max_chars)) {
            let cut = cut
                .map(|cut| cut + "\n")
                .filter(|cut| cut.len() < line.len());
            let shown = cut.as_ref().map_or(&line[..], |cut| cut.as_bytes());
            crate::output::write_flush(shown)?;
            out_bytes += shown.len();
        }
    }
    let omitted = lines.saturating_sub(max_total);
    if omitted > 0 {
        let notice = format!("[trm: +{omitted} more lines over the --max total — pass --all]\n");
        crate::output::write_flush(notice.as_bytes())?;
        out_bytes += notice.len();
    }
    Ok((lines, raw_bytes, out_bytes))
}

/// What rows of a grep that trm may shorten begin with, and what to find in them.
#[derive(Default)]
struct GrepRows<'a> {
    named: bool,
    /// The one file of `grep -r`: BSD grep names it in each row, GNU grep does not
    only_file: Option<&'a str>,
    numbered: bool,
    any_case: bool,
    whole_words: bool,
    extended: bool,
    fixed: bool,
    /// The rows are those without a match
    inverted: bool,
    /// Rows without a match can stand among the others
    context: bool,
    pattern: &'a str,
    /// Empty where the pattern is not plain text
    texts: Vec<&'a str>,
    /// The file of the row before
    last: RefCell<String>,
    /// How many places in rows were looked up on disk
    looked_up: Cell<usize>,
}

impl<'a> GrepRows<'a> {
    /// Reads only what `is_shortenable_grep` lets through.
    fn read(args: impl IntoIterator<Item = &'a str>) -> Self {
        let (mut words, mut switches) = (Vec::new(), String::new());
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            match arg.strip_prefix('-') {
                None | Some("") => words.push(arg),
                Some(long) if long.starts_with('-') => {}
                Some(short) => {
                    switches.push_str(short);
                    if short.ends_with(['A', 'B', 'C']) {
                        args.next();
                    }
                }
            }
        }
        let has = |letter| switches.contains(letter);
        let pattern = words.first().copied().unwrap_or_default();
        let (either, special) = if has('F') {
            ("\n", "")
        } else if has('E') {
            ("|", "\\.[]*^$+?(){}")
        } else {
            ("\\|", "\\.[]*^$")
        };
        let mut texts: Vec<&str> = pattern.split(either).collect();
        if has('v') || texts.iter().any(|t| t.contains(|c| special.contains(c))) {
            texts.clear();
        }
        Self {
            // grep also names files when it gets several
            named: has('r') || has('R') || has('H') || words.len() > 2,
            only_file: match words[..] {
                [_, file] if !has('H') && file != "-" && !Path::new(file).is_dir() => Some(file),
                _ => None,
            },
            numbered: has('n'),
            any_case: has('i'),
            whole_words: has('w'),
            extended: has('E') && !has('F'),
            fixed: has('F'),
            inverted: has('v'),
            context: ['A', 'B', 'C'].into_iter().any(has),
            pattern,
            texts,
            ..Self::default()
        }
    }

    /// The bytes of `src/a.rs:12:`, or `None` if they cannot be told from the text.
    fn prefix(&self, row: &str) -> Option<usize> {
        // A path is hardly ever longer
        const PATH_MAX: usize = 1024;
        // A tenth of a second or so
        const LOOK_UPS: usize = 10_000;
        let nameless = self.only_file.is_some_and(|file| {
            let after = row.strip_prefix(file);
            !after.is_some_and(|after| after.starts_with([':', '-']))
        });
        if !self.named || nameless {
            return self.text_at(row, 0);
        }
        // Mostly the same file as in the row before
        let last = self.last.borrow().len();
        let same = (last > 0 && row.starts_with(self.last.borrow().as_str()))
            .then(|| self.text_at(row, last + 1))
            .flatten();
        if same.is_some() && row[last..].starts_with(':') {
            return same;
        }
        // Only the disk tells where a name ends that can hold these characters itself
        let mut ends = row
            .match_indices([':', '-'])
            .take_while(|(at, _)| *at <= PATH_MAX)
            .filter_map(|(at, mark)| Some((at, mark, self.text_at(row, at + 1)?)));
        if self.looked_up.get() >= LOOK_UPS {
            let first = || ends.find(|(_, mark, _)| *mark == ":").map(|(.., end)| end);
            return same.or_else(first);
        }
        let is_name = |name: &str| {
            self.looked_up.set(self.looked_up.get() + 1);
            name == "(standard input)" || Path::new(name).exists()
        };
        let (at, _, end) = ends.filter(|(at, ..)| is_name(&row[..*at])).last()?;
        self.last.replace(row[..at].to_string());
        Some(end)
    }

    /// Where the text begins if the file name and the mark after it end at `end`: there, or
    /// after the line number, which has the same mark on both sides.
    fn text_at(&self, row: &str, end: usize) -> Option<usize> {
        if !self.numbered {
            return row.is_char_boundary(end).then_some(end);
        }
        let digits = row
            .get(end..)?
            .bytes()
            .take_while(u8::is_ascii_digit)
            .count();
        let after = *row.as_bytes().get(end + digits)?;
        let mark = match end {
            0 => matches!(after, b':' | b'-'),
            _ => after == row.as_bytes()[end - 1] && matches!(after, b':' | b'-'),
        };
        (digits > 0 && mark).then_some(end + digits + 1)
    }

    /// Where the plain text that was searched for first stands.
    fn first_match(&self, text: &str) -> Option<usize> {
        let folded = |text: &str| match self.any_case {
            true => text.to_ascii_lowercase(),
            false => text.to_string(),
        };
        let text = folded(text);
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let stands_alone = |at: usize, len: usize| {
            !text[..at].ends_with(is_word) && !text[at + len..].starts_with(is_word)
        };
        self.texts
            .iter()
            .filter_map(|wanted| {
                text.match_indices(&folded(wanted))
                    .map(|(at, _)| at)
                    .find(|&at| !self.whole_words || stands_alone(at, wanted.len()))
            })
            .min()
    }

    /// Where grep finds the first match in each text.
    fn ask_grep(&self, texts: &[&str]) -> Vec<Option<usize>> {
        // For one read of 64 KB: a line of 11 KB, or 40 of 1.6 KB
        let mut budget: usize = 128 * 1024 * 1024;
        let mut found = vec![None; texts.len()];
        let mut patterns = self.pattern.split('\n');
        let refers = |p: &str| {
            let mut pairs = p.as_bytes().windows(2);
            pairs.any(|pair| pair[0] == b'\\' && pair[1].is_ascii_digit())
        };
        // grep looks for every match, and may read the rest of the line for each. Where
        // the pattern can be put in a group, let the first one go on to the end
        let whole = !self.fixed
            && patterns.all(|p| !refers(p) && (!self.extended || closes_only_own_in_grep(p)));
        let group = |pattern: &str| {
            // With the character before a whole word
            let (before, after) = match (self.whole_words, self.extended) {
                (false, _) => ("", ""),
                (true, true) => ("(^|[^[:alnum:]_])", "([^[:alnum:]_]|$)"),
                (true, false) => ("\\(^\\|[^[:alnum:]_]\\)", "\\([^[:alnum:]_]\\|$\\)"),
            };
            let pattern = if self.whole_words {
                pattern
            } else {
                without_any_start(pattern)
            };
            if self.extended {
                format!("{before}({pattern}){after}.*")
            } else {
                format!("{before}\\({pattern}\\){after}.*")
            }
        };
        let pattern = if whole {
            let patterns: Vec<_> = self.pattern.split('\n').map(group).collect();
            patterns.join("\n")
        } else {
            self.pattern.to_string()
        };

        let (mut input, mut starts) = (String::new(), Vec::new());
        for text in texts {
            starts.push(input.len());
            let cost = if whole || self.fixed {
                0
            } else {
                text.len().saturating_mul(text.len())
            };
            if let Some(left) = budget.checked_sub(cost) {
                budget = left;
                input.push_str(text);
            }
            input.push('\n');
        }
        let mut command = Command::new("grep");
        command.args(["-a", "-o", "-b", "--color=never"]);
        for (flag, on) in [
            ("-E", self.extended),
            ("-F", self.fixed),
            ("-i", self.any_case),
            ("-w", self.whole_words && !whole),
        ] {
            command.args(on.then_some(flag));
        }
        command.args(["-e", &pattern, "-"]);
        let output = output_for(&mut command, &input).unwrap_or_default();
        for row in output.split(|b| *b == b'\n') {
            let mut parts = row.splitn(2, |b| *b == b':');
            let at = parts.next().and_then(|at| std::str::from_utf8(at).ok());
            let (Some(at), Some(text)) = (at.and_then(|at| at.parse().ok()), parts.next()) else {
                continue;
            };
            let known = input.as_bytes().get(at..);
            let line = starts.partition_point(|start| *start <= at).checked_sub(1);
            if known.is_some_and(|known| known.starts_with(text))
                && let Some(line) = line
            {
                found[line].get_or_insert(at - starts[line]);
            }
        }
        found
    }

    /// The rows cut to `limit` characters, or `None` for one that is left out, fits, or
    /// has its match where it cannot be told. File, line number and match stay.
    fn cut(&self, rows: &[Option<&str>], limit: usize) -> Vec<Option<String>> {
        let mut texts: Vec<_> = rows
            .iter()
            .map(|row| {
                let row = row.filter(|row| row.chars().count() > limit)?;
                let end = self.prefix(row);
                let at = self.first_match(&row[end.unwrap_or(0)..]);
                Some((row, end, at))
            })
            .collect();
        // What stands before a line without a match ends in `-`, if there is anything
        let may_match = |row: &str, end| !self.inverted && !row[..end].ends_with('-');
        let asked: Vec<_> = texts
            .iter_mut()
            .flatten()
            .filter_map(|(row, end, at)| {
                let end = end.unwrap_or(0);
                (at.is_none() && may_match(row, end)).then_some((&row[end..], at))
            })
            .collect();
        if !asked.is_empty() {
            let (asked, places): (Vec<&str>, Vec<_>) = asked.into_iter().unzip();
            for (place, at) in places.into_iter().zip(self.ask_grep(&asked)) {
                *place = at;
            }
        }
        let cut = |(row, end, at): (&str, Option<usize>, Option<usize>)| {
            let known = end.is_some();
            let end = end.unwrap_or(0);
            let (prefix, text) = row.split_at(end);
            let without_match = !may_match(row, end) || end == 0 && self.context;
            if !known {
                // The name is to stay, and nobody knows where it ends
                let cut = at.is_none() && without_match;
                return cut
                    .then(|| crate::style::truncate_chars(row, limit))
                    .flatten();
            }
            let indent = text.len() - text.trim_start().len();
            let at = at.or(without_match.then_some(indent))?;
            // The smallest limit that can be asked for
            let room = limit.saturating_sub(prefix.chars().count()).max(20);
            crate::style::truncate_around(text, room, at).map(|text| format!("{prefix}{text}"))
        };
        texts.into_iter().map(|row| row.and_then(cut)).collect()
    }
}

/// The pattern without a `.*` at its start, which would make every match begin with the line.
fn without_any_start(pattern: &str) -> &str {
    let rest = pattern.strip_prefix('^').unwrap_or(pattern);
    let Some(rest) = rest.strip_prefix(".*") else {
        return pattern;
    };
    let mut next = rest.chars();
    let stands_alone = match next.next() {
        None | Some('*' | '+' | '?' | '{' | '|' | ')' | '$') => false,
        Some('\\') => !matches!(next.next(), None | Some('+' | '?' | '{' | '|' | ')')),
        Some(_) => true,
    };
    if stands_alone {
        without_any_start(rest)
    } else {
        pattern
    }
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

/// How much of a search to show. A limit that was asked for is kept to the letter.
#[derive(Clone, Copy)]
struct Limits {
    total: usize,
    per_file: usize,
    per_file_asked: bool,
    chars: usize,
    chars_asked: bool,
}

impl Limits {
    const NONE: Self = Self {
        total: usize::MAX,
        per_file: usize::MAX,
        per_file_asked: false,
        chars: usize::MAX,
        chars_asked: false,
    };
}

fn format_grouped_or_raw(
    raw_str: &str,
    form: &RgForm<'_>,
    raw_bytes: usize,
    has_stdin_rows: bool,
    opts: &SearchOptions,
    cfg: &Config,
) -> (Option<String>, &'static str, u8) {
    // The default limit per file must not hide matches that `--max N` asked for
    let lifted = opts.max_total.is_some() && cfg.rg_per_file == Config::default().rg_per_file;
    let limits = Limits {
        total: if opts.all {
            usize::MAX
        } else {
            opts.max_total.unwrap_or(cfg.rg_max_total)
        },
        per_file: if opts.all || (opts.per_file.is_none() && lifted) {
            usize::MAX
        } else {
            opts.per_file.unwrap_or(cfg.rg_per_file)
        },
        per_file_asked: opts.per_file.is_some(),
        chars: opts.max_chars.unwrap_or(cfg.rg_max_chars),
        chars_asked: opts.max_chars.is_some(),
    };
    let keep_order = form.sorted;
    let find = |lines: &[&str]| form.first_matches(lines);
    let only = form.only_path();
    let formatted = format_matches(raw_str, only, limits, keep_order, &find);
    // A limit that was asked for holds even where cutting makes the output longer
    let asked = opts.max_total.is_some() || opts.per_file.is_some() || opts.max_chars.is_some();
    let cuts = asked
        && !opts.all
        && formatted.as_ref().map(|(text, _)| text)
            != format_matches(raw_str, only, Limits::NONE, keep_order, &find)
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

/// Lines of a file that are shown whole, 1-based and inclusive.
struct Block<'a> {
    path: &'a str,
    start: usize,
    end: usize,
    /// The lines of the matches it was opened for
    matches: Vec<usize>,
}

/// When a search is laser-focused (1..=3 hits, or `--block` forced), expand each hit to its
/// enclosing function/method block (or ±8 raw lines) so the agent can edit in 1 tool call.
/// Like grouped output, the hits opened are the first by path unless `keep_order`.
/// The error says why the rows are shown instead.
fn try_expand_blocks(
    raw: &str,
    only: &str,
    forced: bool,
    keep_order: bool,
) -> Result<String, String> {
    const NO_BLOCK: &str = "these matches have no block to show";
    let mut hits: Vec<(&str, usize, &str)> = Vec::new();
    for row in parse_rows(raw, only).ok_or(NO_BLOCK)? {
        // Never open ripgrep's stdin label as a local file.
        if row.path == "<stdin>" {
            return Err("standard input has no file to open".into());
        }
        if row.sep == ':' {
            hits.push((row.path, row.num.parse().map_err(|_| NO_BLOCK)?, row.text));
        }
    }
    if hits.is_empty() || !forced && hits.len() > AUTO_BLOCK_MAX_MATCHES {
        return Err(NO_BLOCK.into());
    }
    if !keep_order {
        // Stable: hits in one file stay in line order
        hits.sort_by_key(|hit| hit.0);
    }

    // Read once, so that all blocks of a file are from the same moment
    let mut files: BTreeMap<&str, String> = BTreeMap::new();
    let mut blocks: Vec<Block<'_>> = Vec::new();
    for &(path, line, captured) in hits.iter().take(AUTO_BLOCK_MAX_MATCHES) {
        let refuse = |why: &str| format!("{} {why}", crate::style::escape_controls(path));
        if !files.contains_key(path) {
            files.insert(path, read_as_rg(path).map_err(refuse)?);
        }
        let lines = crate::read::split_lines_preserving_cr(&files[path]);
        // A file can change after rg exits, even without changing its line count.
        if line == 0 || lines.get(line - 1) != Some(&captured) {
            return Err(refuse("no longer has the line that rg printed"));
        }
        let clean_lines: Vec<&str> = lines
            .iter()
            .map(|l| l.strip_suffix('\r').unwrap_or(l))
            .collect();
        let lang = Language::detect(path, None);
        let (start, end) = outline::enclosing_block(&clean_lines, lang, line, BLOCK_MAX_SPAN_LINES)
            .unwrap_or_else(|| {
                let s = line.saturating_sub(BLOCK_FALLBACK_RADIUS).max(1);
                let e = (line + BLOCK_FALLBACK_RADIUS).min(lines.len());
                (s, e)
            });

        if blocks
            .iter()
            .any(|b| b.path == path && b.start <= start && end <= b.end)
        {
            continue;
        }
        // Blocks that share lines become one, so that no line is printed twice
        let shares = |b: &Block<'_>| b.path == path && b.start <= end && start <= b.end;
        let place = blocks.iter().position(shares).unwrap_or(blocks.len());
        let mut block = Block {
            path,
            start,
            end,
            matches: Vec::new(),
        };
        for shared in blocks.iter().filter(|b| shares(b)) {
            block.start = block.start.min(shared.start);
            block.end = block.end.max(shared.end);
            block.matches.extend(&shared.matches);
        }
        block.matches.push(line);

        let (mut total_lines, mut total_bytes) = (0, 0);
        for b in blocks.iter().filter(|b| !shares(b)).chain([&block]) {
            let shown = block_lines(b, &files);
            total_lines += shown.len();
            total_bytes += shown.iter().map(|l| l.len() + 1).sum::<usize>();
        }
        if total_lines > BLOCK_TOTAL_LINE_CAP || total_bytes > BLOCK_TOTAL_KB_CAP * 1024 {
            if blocks.is_empty() {
                let why = format!("has a block of over {BLOCK_TOTAL_KB_CAP} KB around the match");
                return Err(refuse(&why));
            }
            break;
        }
        blocks.retain(|b| !shares(b));
        blocks.insert(place, block);
    }

    let is_shown = |path: &str, line: usize| {
        let mut blocks = blocks.iter();
        blocks.any(|b| b.path == path && b.start <= line && line <= b.end)
    };
    let left_out = hits.iter().filter(|hit| !is_shown(hit.0, hit.1)).count();
    if left_out > 0 && !forced {
        return Err(NO_BLOCK.into());
    }
    let mut out = String::new();
    for block in &blocks {
        if !out.is_empty() {
            out.push('\n');
        }
        let Block {
            path, start, end, ..
        } = block;
        let matches: Vec<String> = block.matches.iter().map(|n| format!("L{n}")).collect();
        let matches = matches.join(", ");
        out.push_str(&format!("{path} [L{start}-L{end}] (match {matches}):\n"));
        for l in block_lines(block, &files) {
            out.push_str(l);
            out.push('\n');
        }
    }
    if left_out > 0 {
        out.push_str(&format!(
            "[trm: +{left_out} more matches — pass --no-block for grouped list]\n"
        ));
    }
    Ok(out)
}

fn block_lines<'a>(block: &Block<'_>, files: &'a BTreeMap<&str, String>) -> Vec<&'a str> {
    let content = files.get(block.path).map_or("", String::as_str);
    let mut lines = crate::read::split_lines_preserving_cr(content);
    lines.truncate(block.end);
    lines.split_off(block.start - 1)
}

/// The text of a file with the lines rg counts, or why there is none.
fn read_as_rg(path: &str) -> Result<String, &'static str> {
    // A named pipe has nothing left to read, and would wait for it
    if !fs::metadata(path).is_ok_and(|file| file.is_file()) {
        return Err("is not a regular file");
    }
    let bytes = fs::read(path).map_err(|_| "cannot be read again")?;
    let text = String::from_utf8(bytes).map_err(|_| "is not UTF-8")?;
    // rg leaves out a byte-order mark
    Ok(match text.strip_prefix('\u{feff}') {
        Some(text) => text.to_string(),
        None => text,
    })
}

/// One row of rg's output.
struct Row<'a> {
    path: &'a str,
    /// rg printed the path with it
    named: bool,
    num: &'a str,
    /// ':' for a match, '-' for context
    sep: char,
    text: &'a str,
}

/// `1-2/b.bin: binary file matches (found "\0" byte around offset 7)`: about a file, not a
/// row of one, though its name can start like a row. A row can hold the same text, as in a
/// log of an earlier search, but what comes before it then names no file.
fn is_binary_notice(line: &[u8]) -> bool {
    binary_notice(line).is_some()
}

/// The file that such a line is about.
fn binary_notice(line: &[u8]) -> Option<&[u8]> {
    const FOUND: &[u8] = b" (found \"\\0\" byte around offset ";
    let end = line.windows(FOUND.len()).rposition(|at| at == FOUND)?;
    let name = [
        &b": binary file matches"[..],
        b": WARNING: stopped searching binary file after match",
    ]
    .iter()
    .find_map(|says| line[..end].strip_suffix(*says))?;
    let known =
        line.trim_ascii_end().ends_with(b")") && Path::new(OsStr::from_bytes(name)).exists();
    known.then_some(name)
}

/// The same rows as rg prints them on a terminal: the name once above a file's rows, and an
/// empty line between files. `None` where rg names no file. `in_order`: rg searched one file
/// after another, and then puts no empty line above what it says about a binary file.
fn terminal_layout(output: &[u8], in_order: bool) -> Option<Vec<u8>> {
    let mut headed = Vec::with_capacity(output.len());
    let mut last: Option<(&[u8], usize)> = None;
    let mut gap = false;
    for line in output.split_inclusive(|&b| b == b'\n') {
        if line == b"\0\n" {
            gap = true;
            continue;
        }
        let Some(nul) = line.iter().position(|&b| b == 0) else {
            // What rg says about a binary file, right below its rows if it has any
            let name = binary_notice(line)?;
            let rows = last.is_some_and(|(file, line)| file == name && line != usize::MAX);
            let above: &[u8] = match rows {
                true if gap => b"--\n",
                false if !in_order && !headed.is_empty() => b"\n",
                _ => b"",
            };
            headed.extend_from_slice(above);
            headed.extend_from_slice(line);
            last = Some((name, usize::MAX));
            gap = false;
            continue;
        };
        let (path, row) = (&line[..nul], &line[nul + 1..]);
        let digits = row.iter().take_while(|b| b.is_ascii_digit()).count();
        let number = std::str::from_utf8(&row[..digits]).ok()?.parse().ok()?;
        // A file given twice is printed twice
        if last.is_some_and(|(file, line)| file == path && line < number) {
            headed.extend_from_slice(if gap { b"--\n" } else { b"" });
        } else {
            headed.extend_from_slice(if headed.is_empty() { b"" } else { b"\n" });
            headed.extend_from_slice(path);
            headed.push(b'\n');
        }
        headed.extend_from_slice(row);
        last = Some((path, number));
        gap = false;
    }
    last.map(|_| headed)
}

/// Turn `path NUL 12:text` back into `path:12:text`, context rows into `path-12-text`,
/// and a lone NUL into `--`. Also counts the bytes that are line numbers.
fn restore_separators(output: &[u8]) -> (Vec<u8>, usize) {
    let mut native = Vec::with_capacity(output.len());
    let mut number_bytes = 0;
    for line in output.split_inclusive(|&b| b == b'\n') {
        let start = native.len();
        native.extend_from_slice(line);
        // The separator trm asked for between context groups
        if line == b"\0\n" {
            native.truncate(start);
            native.extend_from_slice(b"--\n");
            continue;
        }
        // Without a NUL, rg named no file
        let nul = line.iter().position(|&b| b == 0);
        let after = &line[nul.map_or(0, |nul| nul + 1)..];
        let digits = after.iter().take_while(|b| b.is_ascii_digit()).count();
        // Without a line number and its separator, keep the NUL rather than guess
        if let Some(&separator @ (b':' | b'-')) = after.get(digits)
            && digits > 0
            && (nul.is_some() || !is_binary_notice(line))
        {
            number_bytes += digits + 1;
            if let Some(nul) = nul {
                native[start + nul] = separator;
            }
        }
    }
    (native, number_bytes)
}

/// `path NUL 12:text`, or `12:text` from `only` where rg names no file: `:` for a match,
/// `-` for context.
fn parse_rg_line<'a>(line: &'a str, only: &'a str) -> Option<Row<'a>> {
    let named = line.split_once('\0');
    if named.is_none() && is_binary_notice(line.as_bytes()) {
        return None;
    }
    let (path, rest) = named.unwrap_or((only, line));
    let end = rest.find(|c: char| !c.is_ascii_digit())?;
    let sep = rest[end..].chars().next()?;
    (end > 0 && matches!(sep, ':' | '-') && !path.is_empty()).then(|| Row {
        path,
        named: named.is_some(),
        num: &rest[..end],
        sep,
        text: &rest[end + 1..],
    })
}

/// Every match and context row, or `None` if any line is something else. rg names the file
/// in every row or in none, so one row unlike the others is part of a name with a newline.
fn parse_rows<'a>(raw: &'a str, only: &'a str) -> Option<Vec<Row<'a>>> {
    // Only `\n` ends a row: a carriage return belongs to the text
    let rows: Vec<Row<'_>> = raw
        .split_terminator('\n')
        .filter(|line| *line != "\0")
        .map(|line| parse_rg_line(line, only))
        .collect::<Option<_>>()?;
    let named = rows.first().is_some_and(|row| row.named);
    rows.iter().all(|row| row.named == named).then_some(rows)
}

/// A group heading or one-match row must not read as a row of the group above it, as a
/// file named `12-notes.md` or `12` would: `./` keeps it the same file.
fn heading_path(path: &str) -> String {
    let rest = path.trim_start_matches(|c: char| c.is_ascii_digit());
    let as_row = rest.len() < path.len() && (rest.is_empty() || rest.starts_with([':', '-']));
    format!("{}{path}", if as_row { "./" } else { "" })
}

/// Keep the closest context lines, breaking ties in source order. Only needed
/// when at least one, but not all, context lines fit alongside the matches.
fn trim_context(items: &mut Vec<Row<'_>>, limit: usize) -> Option<()> {
    let mut ranks = Vec::with_capacity(items.len());
    let mut previous = None;
    for (i, row) in items.iter().enumerate() {
        let line = row.num.parse::<usize>().ok()?;
        if row.sep == ':' {
            previous = Some(line);
        }
        ranks.push((previous.map_or(usize::MAX, |n| line.abs_diff(n)), i));
    }
    let mut next = None;
    for (row, (distance, _)) in items.iter().zip(&mut ranks).rev() {
        let line = row.num.parse::<usize>().ok()?;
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

/// A row without its indentation. The end stays as it is, and so does a line of nothing but
/// blanks: a search for `\s+$` is about them.
fn without_indent(line: &str) -> &str {
    match line.trim_start_matches([' ', '\t']) {
        "" | "\r" => line,
        text => text,
    }
}

/// `None` unless every row is understood and at least one is a row. Files are listed by
/// path, so a repeated search shows, and cuts, the same files; parallel rg prints them in
/// the order they finish. `keep_order` keeps rg's order when it was asked for one.
/// `first_matches` tells where to cut lines over the limit, to keep the match in view.
fn format_matches(
    raw: &str,
    only: &str,
    limits: Limits,
    keep_order: bool,
    first_matches: &dyn Fn(&[&str]) -> Vec<Option<usize>>,
) -> Option<(String, u8)> {
    let (max_total, per_file) = (limits.total, limits.per_file);
    let mut order: Vec<&str> = Vec::new();
    let mut groups: BTreeMap<&str, (usize, Vec<Row<'_>>)> = BTreeMap::new();

    // Where rg names no file, there is only one
    let mut named = true;
    for row in parse_rows(raw, only)? {
        let (matches, items) = groups.entry(row.path).or_default();
        if items.is_empty() {
            order.push(row.path);
        }
        *matches += usize::from(row.sep == ':');
        named &= row.named;
        items.push(row);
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
    // Lines over the limit, and where in `out` they belong
    let mut long: Vec<(usize, &str)> = Vec::new();
    let mut overflow_files: Vec<(&str, usize)> = Vec::new();
    let mut overflow_matches: usize = 0;
    let mut overflow_context = 0;

    let stdin_only = order.len() == 1 && order[0] == "<stdin>";
    let bare = stdin_only || !named;
    let per_file = if order.len() == 1
        && !limits.per_file_asked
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

        if !bare {
            out.push_str(&heading_path(path));
            if count == 1 && take == 1 {
                out.push(items[0].sep);
            } else {
                out.push_str(&format!(" ({count})\n"));
            }
        }
        for row in &items[..take] {
            out.push_str(row.num);
            out.push(row.sep);
            let text = without_indent(row.text);
            if text.len() > limits.chars && text.chars().count() > limits.chars {
                long.push((out.len(), row.text));
            } else {
                out.push_str(text);
            }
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
            out.push_str(&format!("… (+{omitted} over the {cap} limit{hint})\n"));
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

    if !long.is_empty() {
        let lines: Vec<&str> = long.iter().map(|&(_, line)| line).collect();
        let mut whole = String::with_capacity(out.len() + long.len() * limits.chars);
        let mut done = 0;
        for ((place, line), at) in long.iter().zip(first_matches(&lines)) {
            let text = without_indent(line);
            let indent = line.len() - text.len();
            let at = at.unwrap_or(0).saturating_sub(indent);
            // A line just over the limit can be shorter than its cut form with the note
            let cut = crate::style::truncate_around(text, limits.chars, at)
                .filter(|cut| limits.chars_asked || cut.len() < text.len());
            shortened |= cut.is_some();
            whole.push_str(&out[done..*place]);
            whole.push_str(cut.as_deref().unwrap_or(text));
            done = *place;
        }
        whole.push_str(&out[done..]);
        out = whole;
    }

    let tuning = if cap_hits == 0 && !shortened {
        telemetry::RG_COMPLETE_ROWS
    } else {
        cap_hits
    };
    Some((out, tuning))
}

/// Paths by folder, cut at 80. `keep_order` keeps the order rg was asked for, which can
/// name a folder again.
fn format_files_list(raw: &str, show_all: bool, keep_order: bool) -> String {
    let mut files: Vec<(String, String)> = raw
        .split_terminator('\n')
        .map(|f| {
            let p = Path::new(f);
            let dir = p
                .parent()
                .map(|d| d.to_string_lossy().into_owned())
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| ".".to_string());
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| f.to_string());
            (dir, name)
        })
        .collect();
    if files.len() <= 20 {
        return raw.to_string();
    }
    if !keep_order {
        files.sort_unstable();
    }

    let max_files = if show_all {
        usize::MAX
    } else {
        DEFAULT_MAX_FILES_LIST
    };
    let (shown, hidden) = files.split_at(files.len().min(max_files));
    let mut out = String::new();
    let mut left = shown.len();
    // Group by parent directory to eliminate repeated directory prefixes
    for group in shown.chunk_by(|a, b| a.0 == b.0) {
        let dir = &group[0].0;
        out.push_str(&crate::fs_cmd::quote_name(dir));
        out.push_str("/ ");
        let names: Vec<String> = group
            .iter()
            .map(|(_, name)| crate::fs_cmd::quote_name(name))
            .collect();
        out.push_str(&names.join(", "));
        left -= group.len();
        let rem = hidden.iter().take_while(|f| f.0 == *dir).count();
        if left == 0 && rem > 0 {
            out.push_str(&format!(" (+{rem} more)"));
        }
        out.push('\n');
    }

    if !hidden.is_empty() {
        let dirs: BTreeSet<&str> = hidden.iter().map(|(dir, _)| dir.as_str()).collect();
        out.push_str(&format!(
            "[trm: +{} more files across {} dirs — pass --all or narrow path]\n",
            hidden.len(),
            dirs.len()
        ));
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits(total: usize) -> Limits {
        Limits {
            total,
            per_file: 6,
            chars: 180,
            ..Limits::NONE
        }
    }

    /// Every line cut from its start
    fn from_start(lines: &[&str]) -> Vec<Option<usize>> {
        vec![None; lines.len()]
    }

    #[test]
    fn separators_are_restored_only_when_a_line_number_follows() {
        assert_eq!(
            restore_separators(b"a\x001-x\na\x0012:y\n\0\n"),
            (b"a-1-x\na:12:y\n--\n".to_vec(), 5)
        );
        // Without a file name, and with one that ends in a newline
        assert_eq!(
            restore_separators(b"1:x\n2-5-y\nend\n\x003:z\n"),
            (b"1:x\n2-5-y\nend\n:3:z\n".to_vec(), 6)
        );
        // Nothing to read the separator from: the NUL stays rather than guessing
        for row in [&b"a\0\x1b[32m1-x\n"[..], b"a\0text\n", b"a\x0012\n"] {
            assert_eq!(restore_separators(row), (row.to_vec(), 0));
        }
    }

    #[test]
    fn a_line_is_rgs_binary_notice_only_if_it_names_a_file() {
        let notice = |path: &str, end: &str| {
            let text =
                format!("{path}: binary file matches (found \"\\0\" byte around offset 7{end}");
            is_binary_notice(text.as_bytes())
        };
        // The tests run in the folder of the package
        assert!(notice("src/main.rs", ")") && notice("src/main.rs", ")\n"));
        // A row of a log that holds the notice, and a row that goes on after it
        assert!(!notice("400:src/main.rs", ")") && !notice("src/main.rs", ") seen"));
        assert!(!is_binary_notice(b"12:call(needle, 7)"));
        let stopped = "src/main.rs: WARNING: stopped searching binary file after match";
        let stopped = format!("{stopped} (found \"\\0\" byte around offset 7)");
        assert!(is_binary_notice(stopped.as_bytes()));
        // The last one counts: a file can be named like the message
        assert!(!notice(&stopped, ")"));
    }

    #[test]
    fn a_terminal_gets_each_name_once_above_its_rows() {
        let rows = "a\x001-x\na\x002:y\n\0\na\x009:y\n\0\nb\x003:y\n\0\nb\x003:y\n";
        assert_eq!(
            terminal_layout(rows.as_bytes(), false).unwrap(),
            b"a\n1-x\n2:y\n--\n9:y\n\nb\n3:y\n\nb\n3:y\n"
        );
        assert_eq!(terminal_layout(b"3:y\n", false), None);
        // The tests run in the folder of the package
        let said = |name: &str| {
            format!("{name}: binary file matches (found \"\\0\" byte around offset 6)\n")
        };
        let (main, cli) = (said("src/main.rs"), said("src/cli.rs"));
        let rows = format!("{main}src/cli.rs\x003:y\n{cli}{main}src/map.rs\x003:y\n");
        for (in_order, gap) in [(false, "\n"), (true, "")] {
            assert_eq!(
                String::from_utf8(terminal_layout(rows.as_bytes(), in_order).unwrap()).unwrap(),
                format!("{main}\nsrc/cli.rs\n3:y\n{cli}{gap}{main}\nsrc/map.rs\n3:y\n")
            );
            let only = format!("{main}{cli}");
            assert_eq!(
                String::from_utf8(terminal_layout(only.as_bytes(), in_order).unwrap()).unwrap(),
                format!("{main}{gap}{cli}")
            );
        }
        // A file given twice
        assert_eq!(
            terminal_layout(format!("{main}{main}").as_bytes(), false).unwrap(),
            format!("{main}\n{main}").as_bytes()
        );
        for (args, sorted) in [
            (&["x"][..], false),
            (&["--sort", "path", "x"], true),
            (&["--sortr=path", "x"], true),
            (&["--sort=path", "--sort", "none", "x"], false),
        ] {
            let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
            assert_eq!(rg_form(&args).unwrap().sorted, sorted, "{args:?}");
        }
    }

    #[test]
    fn a_long_file_list_counts_every_file_it_leaves_out() {
        let list = |per_dir: &[usize]| -> String {
            let names = |(dir, count): (usize, &usize)| -> String {
                (0..*count).map(|i| format!("d{dir}/f{i:02}\n")).collect()
            };
            per_dir.iter().enumerate().map(names).collect()
        };
        let short = list(&[20]);
        assert_eq!(format_files_list(&short, false, false), short);
        let cut = format_files_list(&list(&[50, 40, 30, 5]), false, false);
        assert!(cut.contains("d1/ f00, "), "{cut}");
        assert!(cut.contains("f29 (+10 more)\n"), "{cut}");
        assert!(
            cut.ends_with("[trm: +45 more files across 3 dirs — pass --all or narrow path]\n"),
            "{cut}"
        );
        // Cut within the last folder
        let last = format_files_list(&list(&[90]), false, false);
        assert!(
            last.contains("[trm: +10 more files across 1 dirs"),
            "{last}"
        );
        let all = format_files_list(&(list(&[50, 40]) + "top\n"), true, false);
        assert_eq!(all.matches(", f").count(), 88, "{all}");
        assert!(
            all.starts_with("./ top\n") && !all.contains("more"),
            "{all}"
        );
    }

    #[test]
    fn a_file_list_keeps_the_order_that_was_asked_for() {
        let pairs = |n: usize| -> String {
            let pair = |i| format!("a/f{i:03}\nz/f{i:03}\nz/g{i:03}\n");
            (0..n).rev().map(pair).collect()
        };
        let all = format_files_list(&pairs(8), false, true);
        assert!(
            all.starts_with("a/ f007\nz/ f007, g007\na/ f006\n"),
            "{all}"
        );
        // The first 80 as rg lists them; the cut falls between the two files of one folder
        let cut = format_files_list(&pairs(39), false, true);
        assert!(
            cut.contains("z/ f012 (+1 more)\n[trm: +37 more files across 2 dirs"),
            "{cut}"
        );
        // Otherwise by path, however rg came by them
        let sorted = format_files_list(&pairs(8), false, false);
        assert!(sorted.starts_with("a/ f000, f001, "), "{sorted}");
    }

    #[test]
    fn grep_rows_keep_their_file_and_line_when_cut_around_a_match() {
        let rows = |args: &str| {
            let args: Vec<String> = args.split(' ').map(String::from).collect();
            move |row: &str, limit| {
                let rows = GrepRows::read(args.iter().map(String::as_str));
                rows.cut(&[Some(row)], limit).remove(0)
            }
        };
        let (x, y) = ("x".repeat(100), "y".repeat(100));
        // The tests run in the folder of the package
        for (args, row, want) in [
            (
                "needle f",
                format!("{x}needle{y}"),
                "[+87 chars] …xxxxxxxxxxxxxneedleyyyyyyyyyyyyyyyyyyyyy… [+79 chars]",
            ),
            (
                "-n -A 3 needle f",
                format!("7:{x}needle{y}"),
                "7:[+88 chars] …xxxxxxxxxxxxneedleyyyyyyyyyyyyyyyyyyyy… [+80 chars]",
            ),
            (
                "-rn needle .",
                format!("Cargo.toml-7-{x}needle"),
                "Cargo.toml-7-[+79 chars] …xxxxxxxxxxxxxxxxxxxxxneedle",
            ),
            // Names are looked for in the text only
            (
                "-rn toml .",
                format!("Cargo.toml:7:{x}toml"),
                "Cargo.toml:7:[+77 chars] …xxxxxxxxxxxxxxxxxxxxxxxtoml",
            ),
            (
                "-ni -B1 NeeDle f",
                format!("7:{x}neeDLE"),
                "7:[+68 chars] …xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxneeDLE",
            ),
            (
                "-w needle f",
                format!("needles{x} needle"),
                "[+74 chars] …xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx needle",
            ),
            (
                "-E no|needle f",
                format!("{x}needle"),
                "[+66 chars] …xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxneedle",
            ),
            (
                "no\\|needle( f",
                format!("{x}needle("),
                "[+67 chars] …xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxneedle(",
            ),
            (
                "n.*le f",
                format!("{x}needle"),
                "[+66 chars] …xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxneedle",
            ),
            // No match: the start, or what follows the indentation
            (
                "-C1 n.*le f",
                format!("{}{x}", " ".repeat(50)),
                "[+37 chars] …             xxxxxxxxxxxxxxxxxxxxxxxxxxx… [+73 chars]",
            ),
            (
                "-v needle f",
                format!("{x}needle"),
                "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx… [+66 chars]",
            ),
            // The name of the file cannot be told from the text
            (
                "-rnC1 needle .",
                format!("no/such-7-{x}"),
                "no/such-7-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxx… [+70 chars]",
            ),
            // One file: BSD grep names it all the same
            (
                "-rn needle src/search.rs",
                format!("7:{x}needle"),
                "7:[+68 chars] …xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxneedle",
            ),
            (
                "-rn needle src/search.rs",
                format!("src/search.rs:7:{x}needle"),
                "src/search.rs:7:[+82 chars] …xxxxxxxxxxxxxxxxxxneedle",
            ),
            (
                "needle src/search.rs f",
                format!("src/search.rs-7{x}needle"),
                "src/search.rs-[+81 chars] …xxxxxxxxxxxxxxxxxxxxneedle",
            ),
            (
                "needle tests/integration/search.rs f",
                format!("tests/integration/search.rs:{x}needle"),
                "tests/integration/search.rs:[+86 chars] …xxxxxxxxxxxxxxneedle",
            ),
        ] {
            assert_eq!(rows(args)(&row, 40).as_deref(), Some(want), "{args}");
        }
        assert_eq!(rows("-rn needle .")("Cargo.toml:7:needle", 40), None);
        // Neither the name nor the match may be lost
        let unknown = format!("no/such:7:{x}needle");
        assert_eq!(rows("-rn needle .")(&unknown, 40), None);
        assert_eq!(rows("-rn n.*le .")(&unknown, 40), None);
        let stdin = format!("(standard input):7:{x}needle");
        let want = "(standard input):7:[+85 chars] …xxxxxxxxxxxxxxxneedle";
        assert_eq!(rows("-Hn needle")(&stdin, 40).as_deref(), Some(want));
    }

    /// Each `:` and `-` of a row could end the name of its file, and only the disk tells.
    #[test]
    fn long_rows_need_few_look_ups() {
        let text = "10:00:00.123-05:00 a-b-c: d-e:f ".repeat(20);
        for (args, mark) in [("-rn needle .", ":"), ("-rn -C 3 needle .", "-")] {
            let args: Vec<&str> = args.split(' ').collect();
            let rows = GrepRows::read(args);
            for i in 1..5000 {
                let row = format!("Cargo.toml{mark}{i}{mark}{text}needle");
                let cut = rows.cut(&[Some(&row)], 60).remove(0).unwrap();
                assert!(
                    cut.starts_with(&format!("Cargo.toml{mark}{i}{mark}")),
                    "{cut}"
                );
                assert!(cut.ends_with("needle"), "{cut}");
            }
            assert!(rows.looked_up.get() < 11_000, "{}", rows.looked_up.get());
        }
        // A line number has the same mark on both sides, also where nothing is looked up
        let rows = GrepRows::read(["-rn", "needle", "."]);
        assert_eq!(rows.prefix("Cargo.toml:1:x"), Some(13));
        rows.looked_up.set(usize::MAX);
        assert_eq!(rows.prefix("Cargo.toml-2024:3:x"), Some(18));
        assert_eq!(rows.prefix("Cargo.toml-3-x"), Some(13));
        // Without a number, `-` may belong to the name, and nothing is looked up for ever
        let rows = GrepRows::read(["-r", "needle", "."]);
        for _ in 0..200 {
            let row = format!("Cargo.toml-{text}");
            assert!(rows.cut(&[Some(&row)], 60)[0].is_some());
        }
        let row = format!("src/search.rs:{text}");
        let cut = rows.cut(&[Some(&row)], 60).remove(0);
        assert!(!cut.unwrap_or_default().starts_with("src/search.rs:["));
    }

    #[test]
    fn only_indentation_is_cut_from_a_row() {
        for (line, shown) in [
            ("\t  x \t ", "x \t "),
            ("  x\r", "x\r"),
            // Nothing but blanks: what a search for them is about
            (" \t ", " \t "),
            ("  \r", "  \r"),
            ("", ""),
            ("\u{a0} x\u{a0}", "\u{a0} x\u{a0}"),
        ] {
            assert_eq!(without_indent(line), shown, "{line:?}");
        }
    }

    #[test]
    fn a_pattern_that_closes_a_group_it_did_not_open_is_not_put_in_one() {
        for pattern in ["a|b", "(a)|(?:b(c))", r"a\)|b", "[(]", ""] {
            assert!(closes_only_own(pattern), "{pattern}");
        }
        for pattern in ["a)|(b", "(a))", r"\\)|(b"] {
            assert!(!closes_only_own(pattern), "{pattern}");
        }
        for pattern in [
            r"a\([^)]*\)",
            "[]()]|[^])]",
            "[[:alpha:])]|[[.).])][[=)=])]",
            "[",
        ] {
            assert!(closes_only_own_in_grep(pattern), "{pattern}");
        }
        for pattern in [r"[\])", "[]])", "[[:alpha:]])", "[a[b])", r"\[)]"] {
            assert!(!closes_only_own_in_grep(pattern), "{pattern}");
        }
    }

    #[test]
    fn a_name_with_a_newline_is_not_taken_for_a_row() {
        // rg -H in a file named `12:x`, a newline, `f`
        assert!(parse_rows("12:x\nf\x003:needle\n", "g").is_none());
        let rows = parse_rows("3:needle\n4-after\n", "g").unwrap();
        assert!(rows.iter().all(|row| row.path == "g" && !row.named));
        let rows = parse_rows("12\x003:needle\n", "g").unwrap();
        assert_eq!(
            (rows[0].path, rows[0].num, rows[0].named),
            ("12", "3", true)
        );
        for (path, shown) in [("12", "./12"), ("12-a", "./12-a"), ("1:a", "./1:a")] {
            assert_eq!(heading_path(path), shown);
        }
        for path in ["a12", "12a", "/12", "12/a"] {
            assert_eq!(heading_path(path), path);
        }
    }

    #[test]
    fn paths_that_stand_alone_are_told_from_standard_input() {
        for (args, only) in [
            ("needle f", "f"),
            ("-n needle -g *.rs f", "f"),
            ("-e needle f", "f"),
            ("-ie needle f", "f"),
            ("--regexp=needle -- f", "f"),
            ("-- needle -f", "-f"),
            ("needle", "<stdin>"),
            ("needle -", "<stdin>"),
            ("-e needle", "<stdin>"),
        ] {
            let args: Vec<String> = args.split(' ').map(String::from).collect();
            assert_eq!(rg_form(&args).unwrap().only_path(), only, "{args:?}");
        }
        for (args, patterns, reading) in [
            ("-iw needle f", &["needle"][..], "iw"),
            ("-ine a -eb --regexp=c -e=d f", &["a", "b", "c", "d"], "i"),
            ("--ignore-case -s --smart-case -F -- -x", &["-x"], "isSF"),
        ] {
            let args: Vec<String> = args.split(' ').map(String::from).collect();
            let form = rg_form(&args).unwrap();
            assert_eq!(form.patterns, patterns, "{args:?}");
            assert_eq!(form.reading.iter().collect::<String>(), reading, "{args:?}");
        }
        let numbered = |args: &str| {
            let args: Vec<String> = args.split(' ').map(String::from).collect();
            rg_form(&args).unwrap().numbered
        };
        assert!(numbered("-in x f") && numbered("--line-number x"));
        assert!(!numbered("-i x f") && !numbered("-gn x f") && !numbered("-e -n f"));
    }

    #[test]
    fn files_are_listed_by_path_unless_rg_was_asked_for_an_order() {
        // Parallel rg prints files in whatever order they finish
        let rows = "src/b.rs\x001:needle\nsrc/a.rs\x007:needle\nlib/c.rs\x002:needle\n";
        let (text, _) = format_matches(rows, "<stdin>", limits(50), false, &from_start).unwrap();
        let a = text.find("src/a.rs").unwrap();
        assert!(
            text.find("lib/c.rs").unwrap() < a && a < text.find("src/b.rs").unwrap(),
            "{text}"
        );
        // The same files make the cut on every run
        let (capped, _) = format_matches(rows, "<stdin>", limits(1), false, &from_start).unwrap();
        assert!(capped.starts_with("lib/c.rs"), "{capped}");
        let (kept, _) = format_matches(rows, "<stdin>", limits(50), true, &from_start).unwrap();
        assert!(kept.starts_with("src/b.rs"), "{kept}");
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
        let out = try_expand_blocks(&rows, "<stdin>", true, false).unwrap();
        assert_eq!(heads(&out), [file("a"), file("b"), file("c")], "{out}");
        assert!(out.contains("+1 more matches"), "{out}");
        let kept = try_expand_blocks(&rows, "<stdin>", true, true).unwrap();
        assert_eq!(heads(&kept), [file("d"), file("b"), file("c")], "{kept}");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn one_unexpected_row_among_matches_stops_grouping() {
        let rows = "a\x001:needle\na\x002-context\n\x00\nb\x009:needle\n";
        assert!(format_matches(rows, "<stdin>", limits(50), false, &from_start).is_some());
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
                format_matches(&mixed, "<stdin>", limits(50), false, &from_start).is_none(),
                "{odd:?}"
            );
            assert!(
                try_expand_blocks(&mixed, "<stdin>", true, false).is_err(),
                "{odd:?}"
            );
        }
    }

    #[test]
    fn context_limits_preserve_order_and_count_omissions_by_kind() {
        let rows =
            "<stdin>\x001-before\n<stdin>\x002:first\n<stdin>\x003-after\n<stdin>\x004:second\n";
        let (out, caps) = format_matches(rows, "<stdin>", limits(1), false, &from_start).unwrap();
        assert_eq!(caps, telemetry::RG_TOTAL_CAP_HIT);
        assert!(
            out.starts_with("2:first\n… (+3 rows (1 match, 2 context lines)"),
            "{out}"
        );
        let (out, _) = format_matches(rows, "<stdin>", limits(3), false, &from_start).unwrap();
        assert!(
            out.starts_with("1-before\n2:first\n4:second\n… (+1 context line "),
            "{out}"
        );

        let files = "a\x001:first\na\x002-after\nb\x001-before\nb\x002:second\n";
        let (out, _) = format_matches(files, "<stdin>", limits(1), false, &from_start).unwrap();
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
