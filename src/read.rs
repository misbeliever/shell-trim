use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::HashSet;
use std::fs;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

use crate::child::Running;
use crate::cli::{LineRange, NativeOptions, ReadMode, ReadOptions};
use crate::config::ConfigSnapshot;
use crate::filter;
use crate::lang::Language;
use crate::outline;
use crate::telemetry;

const BINARY_SNIFF_BYTES: usize = 8192;
const CHUNK_BYTES: usize = 64 * 1024;
const NOT_UTF8_NOTICE: &str =
    "[trm: invalid UTF-8 shown as \u{fffd} — use 'trm cat' for exact bytes]";

pub(crate) fn is_agent_instruction(path: &str) -> bool {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            [
                "AGENTS.md",
                "CLAUDE.md",
                "GEMINI.md",
                "SKILL.md",
                "copilot-instructions.md",
            ]
            .iter()
            .any(|known| name.eq_ignore_ascii_case(known))
        })
}

/// Run the real `head`, `tail` or `sed`, so bytes, errors and exit codes are its own.
/// A simple slice or single file is copied through trm only to record its size.
pub fn run_native(opts: &NativeOptions) -> Result<ExitCode, String> {
    let mut cmd = Command::new(opts.program);
    cmd.args(&opts.args);
    let Some((path, range)) = &opts.slice else {
        return crate::output::exec_native(cmd);
    };
    let failed = |e: io::Error| format!("failed to run {}: {e}", opts.program);
    let mut child = Running::start(cmd.stdout(Stdio::piped()), false).map_err(failed)?;
    let mut buf = [0u8; 16 * 1024];
    let mut bytes = 0usize;
    let copied = loop {
        match child.read(&mut buf) {
            Ok(0) => break Ok(()),
            Ok(n) => {
                bytes += n;
                if let Err(e) = crate::output::write_flush(&buf[..n]) {
                    break Err(e);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => break Err(failed(e)),
        }
    };
    if copied.is_err() {
        child.kill();
    }
    let status = child.wait().map_err(failed)?;
    copied?;

    if status.success() {
        let (path, lang) = log_identity(path);
        telemetry::ReadEvent {
            path: &path,
            lang: lang.name(),
            req_mode: if opts.raw_requested { "raw" } else { "auto" },
            eff_mode: "raw",
            range: range.clone(),
            total_lines: 0,
            raw_bytes: bytes,
            out_bytes: bytes,
            config: None,
        }
        .log();
    }
    Ok(ExitCode::from(crate::output::exit_status(status)))
}

/// The path a read is recorded under, with its detected language.
fn log_identity(path: &str) -> (String, Language) {
    let lang = Language::detect(path, None);
    let path = if path == "-" {
        "<stdin>".to_string()
    } else {
        fs::canonicalize(path)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| path.to_string())
    };
    (path, lang)
}

/// Reads every file, as `cat` does: one that fails is reported and does not stop the
/// others.
pub fn run(opts: &ReadOptions) -> Result<ExitCode, String> {
    let config = OnceCell::new();
    if !opts.more_ranges.is_empty() {
        return run_ranges(opts, &config);
    }
    let multi = opts.paths.len() > 1;
    let mut code = ExitCode::SUCCESS;
    for (idx, path) in opts.paths.iter().enumerate() {
        if multi {
            let header = if idx == 0 {
                format!("==> {path} <==\n")
            } else {
                format!("\n==> {path} <==\n")
            };
            crate::output::write(header.as_bytes())?;
        }
        let Err(error) = run_single(path, opts, &config) else {
            continue;
        };
        if !multi {
            return Err(error);
        }
        report_and_go_on(error)?;
        code = ExitCode::FAILURE;
    }
    Ok(code)
}

/// Several ranges of one file, in the order asked for and headed as several symbols are.
fn run_ranges(opts: &ReadOptions, config: &OnceCell<ConfigSnapshot>) -> Result<ExitCode, String> {
    let path = Path::new(&opts.paths[0]);
    // macOS calls `/dev/stdin < file` a regular file, which is then read on from where the
    // first range ended
    if path
        .metadata()
        .is_ok_and(|meta| !meta.is_file() && !meta.is_dir())
        || path
            .canonicalize()
            .is_ok_and(|real| real.starts_with("/dev/fd"))
    {
        return Err(
            "a pipe or standard input can be read once: ask for one --range that holds them all"
                .into(),
        );
    }
    let mut code = ExitCode::SUCCESS;
    for (idx, range) in opts.range.iter().chain(&opts.more_ranges).enumerate() {
        // The last line of a file may not end in a newline
        let gap = match idx {
            0 => "",
            _ if crate::output::mid_line() => "\n\n",
            _ => "\n",
        };
        let end = range.end.map(|end| format!("L{end}")).unwrap_or_default();
        crate::output::write(format!("{gap}[L{}-{end}]\n", range.start).as_bytes())?;
        let one = ReadOptions {
            range: Some(*range),
            more_ranges: Vec::new(),
            ..opts.clone()
        };
        if let Err(error) = run_single(&opts.paths[0], &one, config) {
            report_and_go_on(error)?;
            code = ExitCode::FAILURE;
        }
    }
    Ok(code)
}

/// Reports a part that failed, after what was printed for it. Output that cannot be written
/// ends the read.
fn report_and_go_on(error: String) -> Result<(), String> {
    if crate::output::write_failed() {
        return Err(error);
    }
    crate::output::write_flush(b"")?;
    eprintln!("trm read: {error}");
    Ok(())
}

/// Claude Code shows a longer result only in part.
const LONG_OUTPUT_BYTES: usize = 30_000;

fn run_single(
    path: &str,
    opts: &ReadOptions,
    config: &OnceCell<ConfigSnapshot>,
) -> Result<(), String> {
    let mode = opts.mode;
    if mode == ReadMode::Raw && opts.range.is_none() && opts.symbol.is_none() && unformatted(opts) {
        return run_raw_stream(path, opts);
    }

    // A symbol is searched for in the whole file; a range only needs its own lines
    let range = opts.range.filter(|_| opts.symbol.is_none());
    let exact = matches!(mode, ReadMode::Auto | ReadMode::Raw) && unformatted(opts);
    let input = match range {
        Some(r) => {
            let scan = if mode == ReadMode::Outline {
                // Without an outline for the language, only the line count is needed
                if Language::detect(path, opts.lang_override.as_deref()).supports_outline() {
                    RangeScan::Whole
                } else {
                    RangeScan::Count
                }
            } else {
                RangeScan::Selected
            };
            read_range(path, r, scan)?
        }
        None => Input::whole(read_input(path)?),
    };

    // Binary file guard
    if input.binary {
        if range.is_some() && input.total_lines.is_none() {
            return crate::output::write("[trm: binary file — skipped]\n".as_bytes());
        }
        return skip_binary(Some(input.file_bytes));
    }

    // Reaching the requested end already proves the start exists.
    if let (Some(r), Some(total_lines)) = (range, input.total_lines) {
        if total_lines == 0 {
            return Ok(());
        }
        check_start(r, total_lines)?;
    }

    // An unformatted range is the file's own bytes
    if let Some(r) = range
        && exact
    {
        let lang = Language::detect(path, opts.lang_override.as_deref());
        return emit_exact(
            path,
            lang,
            opts,
            &input.bytes,
            opts.mode.as_str(),
            Some(r.format()),
            input.total_lines.unwrap_or(0),
            None,
        );
    }

    let (content, marker) = decode_marked(path, &input.bytes)?;
    let all_lines: Vec<&str> = split_lines_preserving_cr(&content);
    if all_lines.is_empty() {
        return Ok(());
    }
    // A selected slice cannot supply the file's line count. Zero logs as unknown.
    let total_lines = if range.is_some() {
        input.total_lines.unwrap_or(0)
    } else {
        all_lines.len()
    };

    let lang = Language::detect(path, opts.lang_override.as_deref());

    // Handle -s / --symbol jump (always outputs exact raw lines of matched symbol(s))
    if let Some(ref sym) = opts.symbol {
        return run_symbol_read(path, &all_lines, input.file_bytes, lang, sym, marker, opts)
            .map_err(|message| unmark(&message, marker));
    }

    let slice_start_1based = range.map_or(1, |r| r.start);
    // An outline of a range is read from the whole file, so its symbols keep their own
    // line numbers and extents; every other range read holds only its own lines
    let whole_file_range = range
        .filter(|_| mode == ReadMode::Outline && lang.supports_outline())
        .map(|r| {
            (
                r.start,
                r.end.unwrap_or(all_lines.len()).min(all_lines.len()),
            )
        });
    let slice_lines: &[&str] = match whole_file_range {
        Some((start, end)) => &all_lines[start - 1..end],
        None => &all_lines,
    };

    // Baseline raw byte count for fair telemetry (the slice if ranged, else whole file)
    let baseline_bytes = if range.is_some() {
        slice_lines.iter().map(|l| l.len() + 1).sum()
    } else {
        input.file_bytes
    };

    // Decide effective mode (honoring optional ~/.config/trm/config.toml thresholds)
    let snapshot = config.get_or_init(|| ConfigSnapshot::load(opts.log_stats));
    let cfg = &snapshot.settings;
    let is_markdown_instruction = lang == Language::Markdown && is_agent_instruction(path);
    let byte_outline = (mode == ReadMode::Auto
        && range.is_none()
        && !is_markdown_instruction
        && matches!(lang, Language::Markdown | Language::Json | Language::Yaml)
        && cfg.outline_bytes != 0
        && baseline_bytes >= cfg.outline_bytes)
        .then(|| outline::extract_outline(&strip_cr_lines(slice_lines), lang));
    let outline_by_bytes = byte_outline
        .as_ref()
        .is_some_and(|entries| entries.len() >= 3);
    let is_minified_auto = mode == ReadMode::Auto
        && range.is_none()
        && !is_markdown_instruction
        && !outline_by_bytes
        && total_lines <= cfg.small_lines
        && baseline_bytes >= cfg.minified_bytes;

    let mut eff_mode_label: Option<&'static str> = None;
    let mut skip_max_chars_in_limits = false;

    let mut eff_mode = match mode {
        ReadMode::Auto => {
            if range.is_some() || is_markdown_instruction {
                ReadMode::Raw
            } else if outline_by_bytes {
                ReadMode::Outline
            } else if total_lines <= cfg.small_lines && !is_minified_auto {
                ReadMode::Raw
            } else if total_lines > cfg.outline_lines && lang.supports_outline() {
                ReadMode::Outline
            } else {
                ReadMode::Minimal
            }
        }
        explicit => explicit,
    };

    // Shortened lines, or the file's own when that would not make the output smaller
    let shortened = |eff_mode: &mut ReadMode| {
        let rows = format_shortened(slice_lines, slice_start_1based, lang, opts.line_numbers);
        if !opts.line_numbers && printed_bytes(&rows) >= baseline_bytes {
            *eff_mode = ReadMode::Raw;
            // Free the unused copy before making another
            drop(rows);
            format_raw(slice_lines, slice_start_1based, false)
        } else {
            rows
        }
    };

    let output_rows: Vec<Row> = if is_minified_auto {
        let cap = opts.max_chars.unwrap_or(300);
        let formatted = format_minified_lines(
            slice_lines,
            slice_start_1based,
            total_lines,
            baseline_bytes,
            cap,
            opts.line_numbers,
        );
        let est_bytes = printed_bytes(&formatted);
        if !opts.line_numbers && est_bytes >= baseline_bytes {
            eff_mode = ReadMode::Raw;
            format_raw(slice_lines, slice_start_1based, false)
        } else {
            eff_mode_label = Some("minified");
            skip_max_chars_in_limits = true;
            formatted
        }
    } else {
        match eff_mode {
            ReadMode::Raw => format_raw(slice_lines, slice_start_1based, opts.line_numbers),
            ReadMode::Minimal => shortened(&mut eff_mode),
            ReadMode::Outline => {
                let lines = strip_cr_lines(&all_lines);
                let outlined = match whole_file_range {
                    Some((start, end)) => outline::outline_overlapping(&lines, lang, start, end),
                    None => byte_outline.unwrap_or_else(|| outline::extract_outline(&lines, lang)),
                };
                let scope = match whole_file_range {
                    Some((start, end)) => format!("lines {start}-{end} of {total_lines}"),
                    None => format!("{total_lines} lines"),
                };
                // Few declarations say little, so the file is shown, but an agent cuts what is
                // longer than this: then what is in its functions says more
                let shown = mode == ReadMode::Auto
                    && outlined.len() < 3
                    && baseline_bytes < LONG_OUTPUT_BYTES;
                let outlined = match whole_file_range {
                    None if !shown => outline::with_large_functions(&lines, lang, outlined),
                    _ => outlined,
                };
                if outlined.len() < 3 && mode == ReadMode::Auto {
                    eff_mode = ReadMode::Minimal;
                    shortened(&mut eff_mode)
                } else if outlined.is_empty() {
                    let place = match range {
                        Some(r) => {
                            let end = r.end.unwrap_or(total_lines).min(total_lines);
                            format!("lines {}-{end} of {path}", r.start)
                        }
                        None => path.to_string(),
                    };
                    let reason = if lang.supports_outline() {
                        format!("no outline symbols found in {place} ({total_lines} lines)")
                    } else {
                        format!("no outline for this kind of file: {place} ({total_lines} lines)")
                    };
                    vec![Row::footer(format!("[trm: {reason} — use --raw]"))]
                } else {
                    let (start, end) = whole_file_range.unwrap_or((1, lines.len()));
                    let rows = outline::with_uncovered(&lines, outlined, start, end);
                    let mut v: Vec<Row> = rows.into_iter().map(Row::unnumbered).collect();
                    let (target, result) = match lang {
                        Language::Markdown => ("heading", "section text"),
                        Language::Json | Language::Yaml => ("key", "a key's lines"),
                        _ => ("symbol", "raw code"),
                    };
                    v.push(Row::footer(format!(
                        "[trm: outline of {scope} ({}) — `trm read {} -r START-END` or `-s <{target}>` for {result}]",
                        lang.name(),
                        path_argument(path)
                    )));
                    if mode == ReadMode::Auto && printed_bytes(&v) >= baseline_bytes {
                        eff_mode = ReadMode::Raw;
                        format_raw(slice_lines, slice_start_1based, opts.line_numbers)
                    } else {
                        v
                    }
                }
            }
            ReadMode::Auto => unreachable!(),
        }
    };

    if mode == ReadMode::Auto
        && eff_mode == ReadMode::Raw
        && eff_mode_label.is_none()
        && unformatted(opts)
    {
        emit_exact(
            path,
            lang,
            opts,
            &input.bytes,
            mode.as_str(),
            range.map(|r| r.format()),
            total_lines,
            Some(snapshot),
        )?;
    } else {
        let output_lines = limited(output_rows, opts, !skip_max_chars_in_limits);
        emit_and_log(
            path,
            lang,
            mode.as_str(),
            eff_mode_label.unwrap_or_else(|| eff_mode.as_str()),
            range.map(|r| r.format()),
            total_lines,
            baseline_bytes,
            &output_lines,
            marker,
            opts.log_stats,
            Some(snapshot),
        )?;
    }
    Ok(())
}

/// What a read works from: the whole file, or the lines of a range.
struct Input {
    bytes: Vec<u8>,
    /// In the file, when `bytes` is only a part of it
    total_lines: Option<usize>,
    file_bytes: usize,
    binary: bool,
}

impl Input {
    fn whole(bytes: Vec<u8>) -> Self {
        Self {
            total_lines: None,
            file_bytes: bytes.len(),
            binary: bytes[..bytes.len().min(BINARY_SNIFF_BYTES)].contains(&0),
            bytes,
        }
    }
}

fn open_input(path: &str) -> io::Result<Box<dyn Read>> {
    Ok(if path == "-" {
        Box::new(io::stdin().lock())
    } else {
        Box::new(File::open(path)?)
    })
}

fn read_failed(path: &str, e: io::Error) -> String {
    if path == "-" {
        format!("failed reading stdin: {e}")
    } else {
        format!("cannot read '{path}': {e}")
    }
}

/// `None` for a stream, whose size is unknown without reading all of it.
fn skip_binary(file_bytes: Option<usize>) -> Result<(), String> {
    let msg = match file_bytes {
        Some(bytes) => format!(
            "[trm: binary file ({}) — skipped]\n",
            crate::style::fmt_bytes(bytes)
        ),
        None => "[trm: binary input — skipped]\n".to_string(),
    };
    crate::output::write(msg.as_bytes())
}

enum RangeScan {
    /// Keep the range's lines, and stop reading after them
    Selected,
    /// Keep every line: an outline needs the symbols around the range
    Whole,
    /// Keep the range's lines, and count the file's
    Count,
}

/// Scan the file once, keeping the lines `scan` asks for.
fn read_range(path: &str, range: LineRange, scan: RangeScan) -> Result<Input, String> {
    open_input(path)
        .and_then(|input| scan_range(BufReader::with_capacity(CHUNK_BYTES, input), range, scan))
        .map_err(|e| read_failed(path, e))
}

fn scan_range(mut reader: impl BufRead, range: LineRange, scan: RangeScan) -> io::Result<Input> {
    let end = range.end.unwrap_or(usize::MAX);
    let mut bytes = Vec::new();
    let (mut file_bytes, mut newlines) = (0usize, 0usize);
    let (mut binary, mut mid_line) = (false, false);
    let total_lines = loop {
        let chunk = match reader.fill_buf() {
            Ok(chunk) => chunk,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if chunk.is_empty() {
            break Some(newlines + usize::from(mid_line));
        }
        binary |= prefix_contains_nul(chunk, file_bytes);
        // Binary input is skipped whatever was asked: reading on could hold it all
        if binary {
            break None;
        }
        let whole = matches!(scan, RangeScan::Whole);
        for piece in chunk.split_inclusive(|&b| b == b'\n') {
            if whole || (range.start..=end).contains(&(newlines + 1)) {
                bytes.extend_from_slice(piece);
            }
            mid_line = !piece.ends_with(b"\n");
            newlines += usize::from(!mid_line);
        }
        let used = chunk.len();
        file_bytes += used;
        reader.consume(used);
        // A producer can keep the pipe open indefinitely after the requested line.
        if newlines >= end && matches!(scan, RangeScan::Selected) {
            break None;
        }
    };
    Ok(Input {
        bytes,
        total_lines,
        file_bytes,
        binary,
    })
}

/// Whether nothing was asked for that edits the selected lines.
fn unformatted(opts: &ReadOptions) -> bool {
    !opts.line_numbers && opts.max_lines.is_none() && opts.max_chars.is_none()
}

fn check_start(range: LineRange, total_lines: usize) -> Result<(), String> {
    if range.start > total_lines {
        return Err(format!(
            "range start {} exceeds file length ({} lines)",
            range.start, total_lines
        ));
    }
    Ok(())
}

/// Decode for display. Invalid bytes become a marker the input does not hold, so
/// output can tell them from a `\u{fffd}` that was really there. Fails if the input
/// holds every candidate: replaced bytes could not be reported truthfully.
fn decode_marked<'a>(path: &str, bytes: &'a [u8]) -> Result<(Cow<'a, str>, Option<char>), String> {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Ok((Cow::Borrowed(text), None));
    }
    // Noncharacters, then private-use ones: three bytes each, as `\u{fffd}` is, so
    // truncation is unaffected
    let candidates = || ('\u{fdd0}'..='\u{fdef}').chain('\u{e000}'..='\u{f8ff}');
    let used: HashSet<char> = bytes
        .utf8_chunks()
        .flat_map(|chunk| chunk.valid().chars())
        .filter(|c| matches!(c, '\u{e000}'..='\u{f8ff}' | '\u{fdd0}'..='\u{fdef}'))
        .collect();
    let marker = candidates().find(|c| !used.contains(c)).ok_or_else(|| {
        format!(
            "cannot show '{path}' as text: it is not valid UTF-8 and holds every character \
             trm could mark replaced bytes with — use --raw or 'trm cat'"
        )
    })?;
    let mut text = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        text.push_str(chunk.valid());
        if !chunk.invalid().is_empty() {
            text.push(marker);
        }
    }
    Ok((Cow::Owned(text), Some(marker)))
}

fn unmark(text: &str, marker: Option<char>) -> String {
    match marker {
        Some(marker) => text.replace(marker, "\u{fffd}"),
        None => text.to_string(),
    }
}

/// Print selected bytes as they are in the file.
#[allow(clippy::too_many_arguments)]
fn emit_exact(
    path: &str,
    lang: Language,
    opts: &ReadOptions,
    bytes: &[u8],
    requested_mode: &str,
    range: Option<String>,
    total_lines: usize,
    config: Option<&ConfigSnapshot>,
) -> Result<(), String> {
    crate::output::write_flush(bytes)?;
    if opts.log_stats {
        telemetry::ReadEvent {
            path: &log_identity(path).0,
            lang: lang.name(),
            req_mode: requested_mode,
            eff_mode: "raw",
            range,
            total_lines,
            raw_bytes: bytes.len(),
            out_bytes: bytes.len(),
            config,
        }
        .log();
    }
    Ok(())
}

/// The next chunk's length, or 0 at the end.
fn read_some(input: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        match input.read(buf) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            result => return result,
        }
    }
}

/// `--raw` of a whole file: its bytes, copied through in chunks, so memory does not
/// grow with it.
fn run_raw_stream(path: &str, opts: &ReadOptions) -> Result<(), String> {
    let failed = |e| read_failed(path, e);
    let mut input = open_input(path).map_err(failed)?;
    let mut buf = vec![0u8; CHUNK_BYTES];
    // Enough to recognize a binary file before printing anything
    let mut count = 0;
    while count < BINARY_SNIFF_BYTES {
        match read_some(&mut input, &mut buf[count..]).map_err(failed)? {
            0 => break,
            more => count += more,
        }
    }
    if prefix_contains_nul(&buf[..count], 0) {
        let size = (path != "-")
            .then(|| std::fs::metadata(path).ok())
            .flatten()
            .filter(|meta| meta.is_file())
            .map(|meta| meta.len() as usize);
        return skip_binary(size);
    }
    let (mut bytes, mut newlines) = (0usize, 0usize);
    let mut last = b'\n';
    while count > 0 {
        let chunk = &buf[..count];
        bytes += chunk.len();
        newlines += chunk.iter().filter(|&&b| b == b'\n').count();
        last = chunk[count - 1];
        crate::output::write(chunk)?;
        count = read_some(&mut input, &mut buf).map_err(failed)?;
    }
    if bytes == 0 {
        return Ok(());
    }
    crate::output::write_flush(b"")?;

    if opts.log_stats {
        let lang = Language::detect(path, opts.lang_override.as_deref());
        telemetry::ReadEvent {
            path: &log_identity(path).0,
            lang: lang.name(),
            req_mode: opts.mode.as_str(),
            eff_mode: "raw",
            range: None,
            total_lines: newlines + usize::from(last != b'\n'),
            raw_bytes: bytes,
            out_bytes: bytes,
            config: None,
        }
        .log();
    }
    Ok(())
}

fn prefix_contains_nul(bytes: &[u8], previous_bytes: usize) -> bool {
    let sampled = BINARY_SNIFF_BYTES.saturating_sub(previous_bytes);
    bytes[..bytes.len().min(sampled)].contains(&0)
}

fn run_symbol_read(
    path: &str,
    all_lines: &[&str],
    full_file_bytes: usize,
    lang: Language,
    sym: &str,
    marker: Option<char>,
    opts: &ReadOptions,
) -> Result<(), String> {
    if !lang.supports_outline() {
        return Err(format!(
            "-s cannot look for '{sym}': trm does not know the declarations in this kind of file, '{path}' — search it with 'trm rg', then read the lines with -r"
        ));
    }
    let total_lines = all_lines.len();
    let clean_lines = strip_cr_lines(all_lines);
    let exact_yaml = if lang == Language::Yaml {
        outline::find_yaml_path_ranges(&clean_lines, sym)
    } else {
        Vec::new()
    };
    let queries: Vec<&str> = if exact_yaml.is_empty() {
        sym.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect()
    } else {
        Vec::new()
    };

    let mut ranges = exact_yaml;
    let mut missing: Vec<&str> = Vec::new();
    for q in &queries {
        let found = outline::find_symbol_ranges(&clean_lines, lang, q);
        if found.is_empty() {
            if !missing.contains(q) {
                missing.push(q);
            }
        } else {
            for r in outline::without_nested(found) {
                if !ranges.contains(&r) {
                    ranges.push(r);
                }
            }
        }
    }

    if ranges.is_empty() {
        if missing.is_empty() {
            missing.push(sym);
        }
        let missing = missing.iter().map(|name| {
            let found = outline::lines_with(&clean_lines, name);
            format!("-s has no entry for '{name}' in '{path}'{found}")
        });
        let mut msg = missing.collect::<Vec<_>>().join("\n");
        let argument = path_argument(path);
        let suggestions = outline::suggest_symbols(
            &clean_lines,
            lang,
            queries.first().copied().unwrap_or(sym),
            3,
        );
        if !suggestions.is_empty() {
            msg.push_str("\nClosest symbols:\n");
            for s in suggestions {
                msg.push_str("  ");
                msg.push_str(&s);
                msg.push('\n');
            }
            msg.push_str(&format!(
                "(use `trm read {argument} -r START-END` or `-s <name>`, or search with `trm rg`)"
            ));
        } else {
            msg.push_str(&format!(
                " (see `trm read {argument} --outline`, or search with `trm rg`)"
            ));
        }
        return Err(msg);
    }

    let mut rows: Vec<Row> = Vec::new();
    for (idx, &(start, end)) in ranges.iter().enumerate() {
        let s_idx = start.saturating_sub(1).min(total_lines);
        let e_idx = end.min(total_lines);
        if idx > 0 {
            rows.push(Row::note(String::new()));
        }
        rows.push(Row::note(format!("[L{start}-L{end}]")));
        let slice = &all_lines[s_idx..e_idx];
        rows.extend(format_raw(slice, start, opts.line_numbers));
    }
    for name in queries.iter().filter(|name| !missing.contains(name)) {
        if let Some(lines) = outline::declared_elsewhere(&clean_lines, lang, name, &ranges) {
            rows.push(Row::footer(format!(
                "[trm: '{name}' is also declared on {lines}]"
            )));
        }
    }
    for m in missing {
        let sugg = outline::suggest_symbols(&clean_lines, lang, m, 2);
        let found = outline::lines_with(&clean_lines, m);
        if sugg.is_empty() {
            rows.push(Row::footer(format!(
                "[trm: -s has no entry for '{m}'{found}]"
            )));
        } else {
            rows.push(Row::footer(format!(
                "[trm: -s has no entry for '{m}'{found} — closest: {}]",
                sugg.join(" | ")
            )));
        }
    }

    let output_lines = limited(rows, opts, true);
    emit_and_log(
        path,
        lang,
        "symbol",
        "symbol",
        Some(format!("sym:{sym}")),
        total_lines,
        full_file_bytes,
        &output_lines,
        marker,
        opts.log_stats,
        None,
    )
}

/// A path as an argument of `trm read` in a command to copy.
fn path_argument(path: &str) -> String {
    if path.starts_with('-') && path != "-" {
        // Not an option
        return crate::git_cmd::quote_argument(&format!("./{path}"));
    }
    crate::git_cmd::quote_argument(path)
}

/// A line of output before the limits asked for.
struct Row {
    text: String,
    /// The lines of the file it stands for, if they are known
    lines: Option<(usize, usize)>,
    /// Characters already left out at the end of the text
    cut: usize,
    /// How many equal lines in a row it stands for
    times: usize,
    kind: RowKind,
}

#[derive(PartialEq)]
enum RowKind {
    /// From the file
    Text,
    /// Of trm, in its place among the text: never shortened
    Note,
    /// Of trm, about the whole output: never cut off either
    Footer,
}

impl Row {
    fn of_line(text: String, line: usize) -> Self {
        Self {
            lines: Some((line, line)),
            ..Self::unnumbered(text)
        }
    }

    fn unnumbered(text: String) -> Self {
        Self {
            text,
            lines: None,
            cut: 0,
            times: 1,
            kind: RowKind::Text,
        }
    }

    fn note(text: String) -> Self {
        Self {
            kind: RowKind::Note,
            ..Self::unnumbered(text)
        }
    }

    fn footer(text: String) -> Self {
        Self {
            kind: RowKind::Footer,
            ..Self::unnumbered(text)
        }
    }

    /// The line to print, with at most `max_chars` of its own.
    fn print(mut self, max_chars: Option<usize>) -> String {
        if let Some(limit) = max_chars.filter(|_| self.kind == RowKind::Text) {
            let content = self.text.strip_suffix('\r').unwrap_or(&self.text);
            if content.len() > limit
                && let Some((end, _)) = content.char_indices().nth(limit)
            {
                self.cut += content[end..].chars().count();
                self.text.truncate(end);
                self.text.push_str(&format!("… [+{} chars]", self.cut));
                self.cut = 0;
            }
        }
        if self.cut > 0 {
            self.text.push_str(&format!(" … [+{} chars]", self.cut));
        }
        if self.times > 1 {
            self.text.push_str(&format!("  [×{}]", self.times));
        }
        self.text
    }
}

/// The size of the output if no limit applies.
fn printed_bytes(rows: &[Row]) -> usize {
    let marks = |row: &Row| match (row.cut, row.times) {
        (0, 1) => 0,
        (cut, times) => {
            let bare = Row {
                cut,
                times,
                ..Row::unnumbered(String::new())
            };
            bare.print(None).len()
        }
    };
    rows.iter().map(|row| row.text.len() + marks(row) + 1).sum()
}

/// The output within `--max-chars` and `--max-lines`, which say what they leave out.
fn limited(mut rows: Vec<Row>, opts: &ReadOptions, limit_chars: bool) -> Vec<String> {
    let footers = rows.split_off(
        rows.iter()
            .rposition(|row| row.kind != RowKind::Footer)
            .map_or(0, |last| last + 1),
    );
    let cut = match opts.max_lines {
        Some(cap) if rows.len() > cap => {
            let rest = rows.split_off(cap);
            Some(cut_notice(cap, &rows, &rest))
        }
        _ => None,
    };
    let max_chars = opts.max_chars.filter(|_| limit_chars);
    let mut out: Vec<String> = rows.into_iter().map(|row| row.print(max_chars)).collect();
    out.extend(cut);
    out.extend(footers.into_iter().map(|row| row.text));
    out
}

/// The lines of the file that rows stand for, in order and each once.
fn line_ranges(rows: &[Row]) -> Vec<(usize, usize)> {
    let mut lines: Vec<(usize, usize)> = rows.iter().filter_map(|row| row.lines).collect();
    lines.sort_unstable();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for (first, last) in lines {
        match ranges.last_mut() {
            Some(range) if first <= range.1 + 1 => range.1 = range.1.max(last),
            _ => ranges.push((first, last)),
        }
    }
    ranges
}

/// Says which lines of the file `--max-lines` cut off. One row can stand for many of them.
fn cut_notice(cap: usize, shown: &[Row], rest: &[Row]) -> String {
    const MAX_RANGES: usize = 5;
    let left_out = line_ranges(rest);
    // A symbol can be inside another
    let mut ranges = left_out.clone();
    for (first, last) in line_ranges(shown) {
        ranges = ranges
            .into_iter()
            .flat_map(|(from, to)| [(from, to.min(first - 1)), (from.max(last + 1), to)])
            .filter(|(from, to)| from <= to)
            .collect();
    }
    if ranges.is_empty() && !left_out.is_empty() {
        return format!("[trm: cut at --max-lines {cap}: the rest repeats lines shown above]");
    }
    let count = match &ranges[..] {
        [] => rest.len(),
        ranges => ranges.iter().map(|(first, last)| last - first + 1).sum(),
    };
    let lines = if count == 1 { "line" } else { "lines" };
    let head = format!("[trm: truncated {count} more {lines} (--max-lines {cap})");
    let name = |&(first, last): &(usize, usize)| match first == last {
        true => format!("L{first}"),
        false => format!("L{first}-L{last}"),
    };
    if let [range] = &ranges[..] {
        let name = name(range);
        return format!("{head}: {name} — use -r {}]", name.replace('L', ""));
    }
    let mut named: Vec<String> = ranges.iter().take(MAX_RANGES).map(name).collect();
    if named.is_empty() {
        return format!("{head}]");
    }
    if ranges.len() > MAX_RANGES {
        named.push(format!("and {} more ranges", ranges.len() - MAX_RANGES));
    }
    format!("{head}: {} — use -r START-END]", named.join(", "))
}

fn format_minified_lines(
    lines: &[&str],
    start_line: usize,
    total_lines: usize,
    raw_bytes: usize,
    cap: usize,
    line_numbers: bool,
) -> Vec<Row> {
    let width = digit_width(start_line + lines.len());
    let mut out = Vec::with_capacity(lines.len() + 1);
    for (idx, raw_line) in lines.iter().enumerate() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let char_count = line.chars().count();
        let body = if char_count > cap {
            let byte_end = line.char_indices().nth(cap).map_or(line.len(), |(i, _)| i);
            let omitted = char_count - cap;
            format!("{}… (+{omitted} chars)", &line[..byte_end])
        } else {
            raw_line.to_string()
        };
        let lineno = start_line + idx;
        let text = if line_numbers {
            format!("{lineno:>width$}| {body}")
        } else {
            body
        };
        out.push(Row::of_line(text, lineno));
    }
    out.push(Row::footer(format!(
        "[trm: minified/wide file ({}, {total_lines} lines) — lines truncated to {cap} chars; use --raw or -c <N> for full]",
        crate::style::fmt_bytes(raw_bytes)
    )));
    out
}

#[allow(clippy::too_many_arguments)]
fn emit_and_log(
    path: &str,
    lang: Language,
    req_mode: &str,
    eff_mode: &str,
    range: Option<String>,
    total_lines: usize,
    baseline_bytes: usize,
    output_lines: &[String],
    marker: Option<char>,
    log_stats: bool,
    config: Option<&ConfigSnapshot>,
) -> Result<(), String> {
    // Written in chunks: a second copy of a large output is not built
    let mut out_bytes = 0;
    let mut chunk = String::new();
    let mut replaced = false;
    for line in output_lines {
        match marker {
            Some(marker) if line.contains(marker) => {
                replaced = true;
                chunk.push_str(&unmark(line, Some(marker)));
            }
            _ => chunk.push_str(line),
        }
        chunk.push('\n');
        if chunk.len() >= CHUNK_BYTES {
            out_bytes += chunk.len();
            crate::output::write(chunk.as_bytes())?;
            chunk.clear();
        }
    }
    // After every limit, so the notice cannot be cut off
    if replaced {
        chunk.push_str(NOT_UTF8_NOTICE);
        chunk.push('\n');
    }
    out_bytes += chunk.len();
    crate::output::write_flush(chunk.as_bytes())?;

    if log_stats {
        telemetry::ReadEvent {
            path: &log_identity(path).0,
            lang: lang.name(),
            req_mode,
            eff_mode,
            range,
            total_lines,
            raw_bytes: baseline_bytes,
            out_bytes,
            config,
        }
        .log();
    }

    Ok(())
}

fn split_lines_preserving_cr(content: &str) -> Vec<&str> {
    content
        .split_inclusive('\n')
        .map(|line| line.strip_suffix('\n').unwrap_or(line))
        .collect()
}

fn strip_cr_lines<'a>(lines: &[&'a str]) -> Vec<&'a str> {
    lines
        .iter()
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect()
}

fn read_input(path: &str) -> Result<Vec<u8>, String> {
    if path == "-" {
        let mut buf = Vec::new();
        io::stdin()
            .read_to_end(&mut buf)
            .map_err(|e| format!("failed reading stdin: {e}"))?;
        Ok(buf)
    } else {
        fs::read(path).map_err(|e| format!("cannot read '{path}': {e}"))
    }
}

fn format_raw(lines: &[&str], start_line: usize, line_numbers: bool) -> Vec<Row> {
    let max_num = start_line + lines.len().saturating_sub(1);
    let width = digit_width(max_num).max(2);
    lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let num = start_line + i;
            let text = if line_numbers {
                format!("{num:>width$}| {l}")
            } else {
                l.to_string()
            };
            Row::of_line(text, num)
        })
        .collect()
}

fn format_shortened(
    lines: &[&str],
    start_line: usize,
    lang: Language,
    line_numbers: bool,
) -> Vec<Row> {
    let width = digit_width(start_line + lines.len().saturating_sub(1)).max(2);
    filter::shorten_lines(lines, start_line, lang)
        .into_iter()
        .map(|line| {
            let num = line.num;
            let text = if line_numbers {
                format!("{num:>width$}| {}", line.text)
            } else {
                line.text
            };
            Row {
                text,
                lines: Some((num, num + line.times - 1)),
                cut: line.cut,
                times: line.times,
                kind: RowKind::Text,
            }
        })
        .collect()
}

fn digit_width(n: usize) -> usize {
    if n == 0 {
        return 1;
    }
    let mut x = n;
    let mut d = 0;
    while x > 0 {
        d += 1;
        x /= 10;
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn bounded_range_stops_before_the_next_chunk_unless_a_full_scan_is_needed() {
        let data = b"one\ntwo\r\nlast";
        let range = LineRange {
            start: 2,
            end: Some(2),
        };
        let mut reader = BufReader::with_capacity(1, Cursor::new(data));
        let input = scan_range(&mut reader, range, RangeScan::Selected).unwrap();
        assert_eq!(input.bytes, b"two\r\n");
        assert_eq!(input.total_lines, None);
        assert_eq!(reader.into_inner().position(), 9);

        let input = scan_range(Cursor::new(data), range, RangeScan::Count).unwrap();
        assert_eq!(input.total_lines, Some(3));
        assert_eq!(input.bytes, b"two\r\n");
        let input = scan_range(Cursor::new(data), range, RangeScan::Whole).unwrap();
        assert_eq!(input.total_lines, Some(3));
        assert_eq!(input.bytes, data);
    }

    #[test]
    fn binary_input_stops_range_reads_early() {
        let zeros = vec![0u8; 100_000];
        let range = LineRange {
            start: 1,
            end: Some(5),
        };
        for scan in [RangeScan::Selected, RangeScan::Whole, RangeScan::Count] {
            let input = scan_range(Cursor::new(&zeros), range, scan).unwrap();
            assert!(input.binary);
            assert_eq!(input.total_lines, None);
            assert!(
                input.bytes.len() < BINARY_SNIFF_BYTES,
                "{}",
                input.bytes.len()
            );
        }
        // A NUL past the sampled prefix is not binary
        let mut late = b"a\n".repeat(5000);
        late.push(0);
        let input = scan_range(Cursor::new(&late), range, RangeScan::Whole).unwrap();
        assert!(!input.binary);
    }
}
