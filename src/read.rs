use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::{HashSet, VecDeque};
use std::fs;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

use crate::child::Running;
use crate::cli::{LineRange, NativeOptions, ReadMode, ReadOptions};
use crate::config::ConfigSnapshot;
use crate::filter::{self, FilterStrength, FilteredItem};
use crate::lang::{CommentStyle, Language};
use crate::outline;
use crate::read_delta::{DeltaRead, Fingerprint};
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
            overlap_bytes: 0,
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

fn run_single(
    path: &str,
    opts: &ReadOptions,
    config: &OnceCell<ConfigSnapshot>,
) -> Result<(), String> {
    if opts.range.is_none() && opts.symbol.is_none() {
        if let Some(n) = opts.head {
            return run_head_tail(path, n, true, opts);
        }
        if let Some(n) = opts.tail {
            return run_head_tail(path, n, false, opts);
        }
    }

    let mode = opts.mode;
    if mode == ReadMode::Raw && opts.range.is_none() && opts.symbol.is_none() && unformatted(opts) {
        return run_raw_stream(path, opts, config);
    }

    // A symbol is searched for in the whole file; a range only needs its own lines
    let range = opts.range.filter(|_| opts.symbol.is_none());
    let exact = matches!(mode, ReadMode::Auto | ReadMode::Raw) && unformatted(opts);
    let range_cache = range.and_then(|_| {
        if path == "-" || !exact || is_agent_instruction(path) || crate::output::stdout_is_saved() {
            return None;
        }
        let snapshot = config.get_or_init(|| ConfigSnapshot::load(opts.log_stats));
        let observe = opts.log_stats && std::env::var("TRM_NO_TELEMETRY").as_deref() != Ok("1");
        (opts.delta || snapshot.settings.delta_ranges || observe)
            .then(|| DeltaRead::load_range(path))
            .flatten()
    });
    let input = match range {
        Some(r) => {
            let scan = if range_cache.is_some() {
                RangeScan::Fingerprint
            } else if mode == ReadMode::Outline {
                // Without an outline for the language, only the line count is needed
                if Language::detect(path, opts.lang_override.as_deref()).supports_outline() {
                    RangeScan::Whole
                } else {
                    RangeScan::Count
                }
            } else if let Some((lang, strength)) = comment_filter(path, opts) {
                RangeScan::Comments(lang, strength)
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
        if let (Some(cache), Some(hash)) = (range_cache, input.hash) {
            let total_lines = input.total_lines.expect("fingerprinting scans to EOF");
            let snapshot = config.get().expect("range cache requires configuration");
            let enabled =
                (opts.delta || snapshot.settings.delta_ranges) && !telemetry::session_is_shared();
            let now = telemetry::now_secs();
            let end = r.end.unwrap_or(total_lines).min(total_lines);
            let mut out_bytes = input.bytes.len();
            let mut saved = 0;
            // An explicit --raw range is measured but always printed in full
            let replace = enabled && mode == ReadMode::Auto;
            let seen = cache.seen_ranges(hash, now);
            let mut remembered = seen.clone();
            crate::read_delta::mark_seen(&mut remembered, r.start, end, now);
            // Seen lines inside the request, with touching ranges joined so one marker
            // covers them; each part keeps its own time
            let mut runs: Vec<Vec<crate::read_delta::SeenRange>> = Vec::new();
            for &(seen_start, seen_end, since) in &seen {
                let (first, last) = (seen_start.max(r.start), seen_end.min(end));
                if first > last {
                    continue;
                }
                match runs.last_mut() {
                    Some(run) if run.last().is_some_and(|part| part.1 + 1 == first) => {
                        run.push((first, last, since));
                    }
                    _ => runs.push(vec![(first, last, since)]),
                }
            }
            // The lines of the request the session was already shown
            let repeated: usize = runs
                .iter()
                .map(|run| line_span(&input.bytes, r.start, run[0].0, run[run.len() - 1].1).len())
                .sum();
            let mut replaced = 0;
            // Nothing new in the request: the agent lost those lines, or its own limit on
            // output hid them, so they are printed again
            if matches!(&runs[..], [run] if run[0].0 == r.start && run[run.len() - 1].1 == end) {
                runs.clear();
            }
            // Seen ranges are sorted and disjoint, so their spans come in byte order
            let mut printed = 0;
            for run in &runs {
                let (first, last) = (run[0].0, run[run.len() - 1].1);
                let Some((span, marker)) = overlap_marker(&input.bytes, r.start, end, first, last)
                else {
                    continue;
                };
                saved += span.len() - marker.len();
                if replace {
                    replaced += span.len();
                    crate::output::write(&input.bytes[printed..span.start])?;
                    crate::output::write(marker.as_bytes())?;
                    printed = span.end;
                    // Omitted lines still expire at the time they were last shown
                    for &(part_start, part_end, since) in run {
                        crate::read_delta::mark_seen(&mut remembered, part_start, part_end, since);
                    }
                }
            }
            crate::output::write_flush(&input.bytes[printed..])?;
            if replace {
                out_bytes -= saved;
            }
            cache.remember_ranges(hash, now, &remembered);
            if opts.log_stats {
                telemetry::ReadEvent {
                    path: &log_identity(path).0,
                    lang: lang.name(),
                    req_mode: mode.as_str(),
                    eff_mode: if replace && saved > 0 { "delta" } else { "raw" },
                    range: Some(r.format()),
                    total_lines,
                    raw_bytes: input.bytes.len(),
                    out_bytes,
                    // Shown lines printed again, whatever delta left out
                    overlap_bytes: repeated - replaced,
                    config: (!opts.delta).then_some(snapshot),
                }
                .log();
            }
            return Ok(());
        }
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
    // line numbers and extents, and so are its comments, which a string that begins before
    // the range can look like; every other range read holds only its own lines
    let whole_file_range = range
        .filter(|_| {
            mode == ReadMode::Outline && lang.supports_outline()
                || comment_filter(path, opts).is_some()
        })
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

    let mut requested_mode = mode.as_str();
    if mode == ReadMode::Auto
        && eff_mode == ReadMode::Minimal
        && !is_minified_auto
        && range.is_none()
        && unformatted(opts)
        && path != "-"
        && !is_agent_instruction(path)
        && let Ok(path_on_disk) = fs::canonicalize(path)
        && let Some(root) = path_on_disk
            .parent()
            .and_then(crate::repo_preferences::root)
        && let Some((value, _)) =
            crate::repo_preferences::get(root, &format!("read-{}", lang.name()))
    {
        match value.as_str() {
            "outline" if lang.supports_outline() => {
                requested_mode = "trial-outline";
                eff_mode = ReadMode::Outline;
            }
            "raw" => {
                return emit_exact(
                    path,
                    lang,
                    opts,
                    &input.bytes,
                    "trial-raw",
                    None,
                    total_lines,
                    None,
                );
            }
            _ => {}
        }
    }

    // Filtered lines, or the file's own when filtering would not make the output smaller
    let filtered = |strength, eff_mode: &mut ReadMode| {
        let clean_lines = strip_cr_lines(&all_lines);
        let first = match whole_file_range {
            Some(_) => 1,
            None => slice_start_1based,
        };
        let shown = slice_start_1based..slice_start_1based + slice_lines.len();
        let mut items = filter::filter_lines(&clean_lines, first, shown.clone(), lang, strength);
        restore_cr(&mut items, &all_lines, first);
        let formatted = format_filtered(items, shown, opts.line_numbers);
        let est_bytes = printed_bytes(&formatted);
        if !opts.line_numbers && est_bytes >= baseline_bytes {
            *eff_mode = ReadMode::Raw;
            // Free the unused copy before making another
            drop((formatted, clean_lines));
            format_raw(slice_lines, slice_start_1based, false)
        } else {
            formatted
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
            ReadMode::Minimal => filtered(FilterStrength::Minimal, &mut eff_mode),
            ReadMode::Aggressive => filtered(FilterStrength::Aggressive, &mut eff_mode),
            ReadMode::Outline => {
                let outlined = match whole_file_range {
                    Some((start, end)) => {
                        outline::outline_overlapping(&strip_cr_lines(&all_lines), lang, start, end)
                    }
                    None => byte_outline.unwrap_or_else(|| {
                        outline::extract_outline(&strip_cr_lines(slice_lines), lang)
                    }),
                };
                let scope = match whole_file_range {
                    Some((start, end)) => format!("lines {start}-{end} of {total_lines}"),
                    None => format!("{total_lines} lines"),
                };
                if outlined.len() < 3 && mode == ReadMode::Auto {
                    eff_mode = ReadMode::Minimal;
                    filtered(FilterStrength::Minimal, &mut eff_mode)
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
                    vec![Row::footer(format!(
                        "[trm: {reason} — use --minimal or --raw]"
                    ))]
                } else {
                    let mut v: Vec<Row> = outlined.into_iter().map(Row::unnumbered).collect();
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
                    if mode == ReadMode::Auto
                        && outline_by_bytes
                        && !opts.line_numbers
                        && printed_bytes(&v) >= baseline_bytes
                    {
                        eff_mode = ReadMode::Raw;
                        format_raw(slice_lines, slice_start_1based, false)
                    } else {
                        v
                    }
                }
            }
            ReadMode::Auto => unreachable!(),
        }
    };

    let delta_enabled = (opts.delta || cfg.delta) && !telemetry::session_is_shared();
    let delta_read = if eff_mode_label.is_none()
        && eff_mode == ReadMode::Raw
        && matches!(opts.mode, ReadMode::Auto | ReadMode::Raw)
        && range.is_none()
        && opts.max_chars.is_none()
        && opts.max_lines.is_none()
        && !opts.line_numbers
        && !is_agent_instruction(path)
        && path != "-"
        && (delta_enabled || opts.mode == ReadMode::Raw)
    {
        DeltaRead::load(path, delta_enabled).map(|entry| {
            let mut fingerprint = Fingerprint::new();
            fingerprint.write(&input.bytes);
            (entry, fingerprint.finish())
        })
    } else {
        None
    };
    if delta_enabled
        && mode == ReadMode::Auto
        && let Some((now, since)) = delta_read.as_ref().and_then(|(entry, content)| {
            let now = telemetry::now_secs();
            entry
                .unchanged_since(*content, now)
                .map(|since| (now, since))
        })
    {
        let message = format!(
            "[trm: unchanged since full read {} in this session; use --raw if you do not have it]",
            telemetry::fmt_age(since, now)
        );
        if message.len() + 1 < baseline_bytes {
            return emit_and_log(
                path,
                lang,
                "auto",
                "delta",
                None,
                total_lines,
                baseline_bytes,
                &[message],
                None,
                opts.log_stats,
                (!opts.delta).then_some(snapshot),
            );
        }
    }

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
            requested_mode,
            range.map(|r| r.format()),
            total_lines,
            (!opts.delta).then_some(snapshot),
        )?;
    } else {
        let output_lines = limited(output_rows, opts, !skip_max_chars_in_limits);
        emit_and_log(
            path,
            lang,
            requested_mode,
            eff_mode_label.unwrap_or_else(|| eff_mode.as_str()),
            range.map(|r| r.format()),
            total_lines,
            baseline_bytes,
            &output_lines,
            marker,
            opts.log_stats,
            (!opts.delta).then_some(snapshot),
        )?;
    }
    if let Some((entry, content)) = delta_read {
        entry.remember(content, telemetry::now_secs());
    }
    Ok(())
}

/// What a read works from: the whole file, or the lines of a range.
struct Input {
    hash: Option<u64>,
    bytes: Vec<u8>,
    /// In the file, when `bytes` is only a part of it
    total_lines: Option<usize>,
    file_bytes: usize,
    binary: bool,
}

impl Input {
    fn whole(bytes: Vec<u8>) -> Self {
        Self {
            hash: None,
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
    /// Keep every line to the end of the range, or as far as a comment there goes on: its
    /// end tells whether it is one
    Comments(Language, FilterStrength),
    /// Keep the range's lines, and count the file's
    Count,
    /// Keep the range's lines, and fingerprint the whole file
    Fingerprint,
}

/// Scan the file once, keeping the lines `scan` asks for.
fn read_range(path: &str, range: LineRange, scan: RangeScan) -> Result<Input, String> {
    open_input(path)
        .and_then(|input| scan_range(BufReader::with_capacity(CHUNK_BYTES, input), range, scan))
        .map_err(|e| read_failed(path, e))
}

fn scan_range(mut reader: impl BufRead, range: LineRange, scan: RangeScan) -> io::Result<Input> {
    let mut hash = matches!(scan, RangeScan::Fingerprint).then(Fingerprint::new);
    let end = range.end.unwrap_or(usize::MAX);
    let mut bytes = Vec::new();
    let (mut file_bytes, mut newlines) = (0usize, 0usize);
    let (mut binary, mut mid_line) = (false, false);
    // How many lines to keep before asking whether a comment goes on
    let mut enough = end;
    let total_lines = 'read: loop {
        let chunk = match reader.fill_buf() {
            Ok(chunk) => chunk,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if chunk.is_empty() {
            break Some(newlines + usize::from(mid_line));
        }
        if let Some(hash) = &mut hash {
            hash.write(chunk);
        }
        binary |= prefix_contains_nul(chunk, file_bytes);
        // Binary input is skipped whatever was asked: reading on could hold it all
        if binary {
            break None;
        }
        let whole = matches!(scan, RangeScan::Whole | RangeScan::Comments(..));
        for piece in chunk.split_inclusive(|&b| b == b'\n') {
            if whole || (range.start..=end).contains(&(newlines + 1)) {
                bytes.extend_from_slice(piece);
            }
            mid_line = !piece.ends_with(b"\n");
            newlines += usize::from(!mid_line);
            if newlines >= enough
                && let RangeScan::Comments(lang, strength) = scan
            {
                let text = String::from_utf8_lossy(&bytes);
                let lines = split_lines_preserving_cr(&text);
                if !filter::comment_goes_on(&strip_cr_lines(&lines), end, lang, strength) {
                    break 'read None;
                }
                // Twice as many each time, so all of them are read about twice at most
                enough = enough.saturating_mul(2);
            }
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
        hash: hash.map(Fingerprint::finish),
        bytes,
        total_lines,
        file_bytes,
        binary,
    })
}

fn overlap_marker(
    bytes: &[u8],
    start: usize,
    end: usize,
    prior_start: usize,
    prior_end: usize,
) -> Option<(std::ops::Range<usize>, String)> {
    let first = start.max(prior_start);
    let last = end.min(prior_end);
    if first > last {
        return None;
    }
    let span = line_span(bytes, start, first, last);
    let marker =
        format!("[trm: lines {first}-{last} unchanged; use -r {first}-{last} to reprint]\n");
    (marker.len() < span.len()).then_some((span, marker))
}

/// Where lines `first..=last` are in `bytes`, which start at line `start`.
fn line_span(bytes: &[u8], start: usize, first: usize, last: usize) -> std::ops::Range<usize> {
    let mut lines = bytes.split_inclusive(|&byte| byte == b'\n');
    let offset: usize = lines.by_ref().take(first - start).map(<[u8]>::len).sum();
    let length: usize = lines.take(last - first + 1).map(<[u8]>::len).sum();
    offset..offset + length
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
            overlap_bytes: 0,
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
fn run_raw_stream(
    path: &str,
    opts: &ReadOptions,
    config: &OnceCell<ConfigSnapshot>,
) -> Result<(), String> {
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
    let snapshot = (path != "-" && !is_agent_instruction(path))
        .then(|| config.get_or_init(|| ConfigSnapshot::load(opts.log_stats)));
    let (mut bytes, mut newlines) = (0usize, 0usize);
    let mut last = b'\n';
    let mut delta_read = snapshot.and_then(|snapshot| {
        DeltaRead::load(path, opts.delta || snapshot.settings.delta)
            .map(|entry| (entry, Fingerprint::new()))
    });
    while count > 0 {
        let chunk = &buf[..count];
        if let Some((_, fingerprint)) = delta_read.as_mut() {
            fingerprint.write(chunk);
        }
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
            overlap_bytes: 0,
            config: snapshot.filter(|_| !opts.delta),
        }
        .log();
    }
    if let Some((entry, fingerprint)) = delta_read {
        entry.remember(fingerprint.finish(), telemetry::now_secs());
    }
    Ok(())
}

struct StreamSlice {
    /// Each with its newline, if it has one
    lines: Vec<Vec<u8>>,
    start_line: usize,
    total_lines: Option<usize>,
    bytes_read: usize,
    binary: bool,
}

fn run_head_tail(path: &str, n: usize, head: bool, opts: &ReadOptions) -> Result<(), String> {
    let slice = if path == "-" {
        let stdin = io::stdin();
        let mut input = stdin.lock();
        if head {
            read_head(&mut input, n)
        } else {
            read_tail_stream(&mut input, n)
        }
        .map_err(|e| format!("failed reading stdin: {e}"))?
    } else {
        let mut file = File::open(path).map_err(|e| format!("cannot read '{path}': {e}"))?;
        let metadata = file
            .metadata()
            .map_err(|e| format!("cannot read '{path}': {e}"))?;
        if !metadata.file_type().is_file() {
            let mut input = BufReader::new(file);
            if head {
                read_head(&mut input, n)
            } else {
                read_tail_stream(&mut input, n)
            }
            .map_err(|e| format!("cannot read '{path}': {e}"))?
        } else if head {
            let binary =
                read_binary_prefix(&mut file).map_err(|e| format!("cannot read '{path}': {e}"))?;
            let mut input = BufReader::new(file);
            // Known binary: reading lines could hold a file with no newline in memory
            let mut slice = read_head(&mut input, if binary { 0 } else { n })
                .map_err(|e| format!("cannot read '{path}': {e}"))?;
            slice.binary |= binary;
            slice.bytes_read = metadata.len() as usize;
            slice
        } else {
            let seekable = file
                .seek(SeekFrom::End(0))
                .and_then(|_| file.seek(SeekFrom::Start(0)))
                .is_ok();
            if seekable {
                let mut slice = read_tail_file(&mut file, n, opts.line_numbers)
                    .map_err(|e| format!("cannot read '{path}': {e}"))?;
                slice.bytes_read = metadata.len() as usize;
                slice
            } else {
                drop(file);
                let input_file =
                    File::open(path).map_err(|e| format!("cannot read '{path}': {e}"))?;
                let mut input = BufReader::new(input_file);
                read_tail_stream(&mut input, n).map_err(|e| format!("cannot read '{path}': {e}"))?
            }
        }
    };

    if slice.binary {
        let msg = format!(
            "[trm: binary file ({}) — skipped]\n",
            crate::style::fmt_bytes(slice.bytes_read)
        );
        crate::output::write(msg.as_bytes())?;
        return Ok(());
    }
    if !head && n == 0 {
        if let Some(total_lines) = slice.total_lines.filter(|&count| count > 0) {
            return Err(format!(
                "range start {} exceeds file length ({} lines)",
                total_lines + 1,
                total_lines
            ));
        }
        return Ok(());
    }
    if slice.lines.is_empty() && slice.bytes_read == 0 {
        return Ok(());
    }

    let lang = Language::detect(path, opts.lang_override.as_deref());
    let range = if head {
        Some(
            LineRange {
                start: 1,
                end: Some(n.min(slice.lines.len())),
            }
            .format(),
        )
    } else if let Some(total_lines) = slice.total_lines {
        Some(
            LineRange {
                start: slice.start_line,
                end: Some(total_lines),
            }
            .format(),
        )
    } else {
        Some(format!("tail:{n}"))
    };
    let selected = slice.lines.concat();
    let total_lines = slice.total_lines.unwrap_or(0);
    if unformatted(opts) {
        let range = range.unwrap_or_default();
        return emit_exact(
            path,
            lang,
            opts,
            &selected,
            opts.mode.as_str(),
            Some(range),
            total_lines,
            None,
        );
    }
    let (content, marker) = decode_marked(path, &selected)?;
    let line_refs = split_lines_preserving_cr(&content);
    let baseline_bytes = line_refs.iter().map(|line| line.len() + 1).sum();
    let mut rows = format_raw(&line_refs, slice.start_line, opts.line_numbers);
    if !head && slice.total_lines.is_none() {
        // The end was read without a count of the lines before it
        rows.iter_mut().for_each(|row| row.lines = None);
    }
    let output_lines = limited(rows, opts, true);
    emit_and_log(
        path,
        lang,
        opts.mode.as_str(),
        "raw",
        range,
        total_lines,
        baseline_bytes,
        &output_lines,
        marker,
        opts.log_stats,
        None,
    )
}

fn read_head<R: BufRead>(reader: &mut R, n: usize) -> io::Result<StreamSlice> {
    let mut lines = Vec::with_capacity(n.min(1024));
    let mut bytes_read = 0usize;
    let mut binary = false;
    for _ in 0..n {
        let mut bytes = Vec::new();
        let (count, is_binary) = read_line_unless_binary(reader, &mut bytes, bytes_read)?;
        binary |= is_binary;
        if binary || count == 0 {
            break;
        }
        bytes_read += count;
        lines.push(bytes);
    }
    Ok(StreamSlice {
        lines,
        start_line: 1,
        total_lines: None,
        bytes_read,
        binary,
    })
}

fn read_tail_stream<R: BufRead>(reader: &mut R, n: usize) -> io::Result<StreamSlice> {
    let mut kept = VecDeque::with_capacity(n.min(1024));
    let mut total_lines = 0usize;
    let mut bytes_read = 0usize;
    let mut binary = false;
    loop {
        let mut bytes = Vec::new();
        let (count, is_binary) = read_line_unless_binary(reader, &mut bytes, bytes_read)?;
        binary |= is_binary;
        if binary || count == 0 {
            break;
        }
        bytes_read += count;
        total_lines += 1;
        if n > 0 {
            kept.push_back(bytes);
            if kept.len() > n {
                kept.pop_front();
            }
        }
    }
    let lines: Vec<Vec<u8>> = kept.into_iter().collect();
    let start_line = total_lines.saturating_sub(lines.len()) + 1;
    Ok(StreamSlice {
        lines,
        start_line,
        total_lines: Some(total_lines),
        bytes_read,
        binary,
    })
}

fn read_tail_file<R: Read + Seek>(
    reader: &mut R,
    n: usize,
    line_numbers: bool,
) -> io::Result<StreamSlice> {
    let binary = read_binary_prefix(reader)?;
    let length = reader.seek(SeekFrom::End(0))?;
    // Skipped anyway, and a binary tail may have no newline for gigabytes
    if binary {
        return Ok(StreamSlice {
            lines: Vec::new(),
            start_line: 1,
            total_lines: None,
            bytes_read: length as usize,
            binary,
        });
    }
    if n == 0 {
        let (total_lines, bytes_read) = count_file_lines(reader, length)?;
        return Ok(StreamSlice {
            lines: Vec::new(),
            start_line: total_lines.saturating_add(1),
            total_lines: Some(total_lines),
            bytes_read,
            binary,
        });
    }

    if length == 0 {
        return Ok(StreamSlice {
            lines: Vec::new(),
            start_line: 1,
            total_lines: Some(0),
            bytes_read: 0,
            binary,
        });
    }
    let start = find_tail_start(reader, length, n)?;
    // Absolute line numbers need a bounded-memory count of the file prefix.
    let preceding_lines = if line_numbers {
        count_newlines(reader, start)?
    } else {
        0
    };
    reader.seek(SeekFrom::Start(start))?;
    let mut input = BufReader::new(reader);
    let mut lines = Vec::new();
    loop {
        let mut bytes = Vec::new();
        if input.read_until(b'\n', &mut bytes)? == 0 {
            break;
        }
        lines.push(bytes);
    }
    let total_lines = if line_numbers {
        Some(preceding_lines + lines.len())
    } else {
        // Avoid scanning the unselected prefix just to populate telemetry.
        None
    };
    Ok(StreamSlice {
        lines,
        start_line: preceding_lines + 1,
        total_lines,
        bytes_read: length as usize,
        binary,
    })
}

fn find_tail_start<R: Read + Seek>(reader: &mut R, length: u64, n: usize) -> io::Result<u64> {
    reader.seek(SeekFrom::Start(length - 1))?;
    let mut last = [0u8; 1];
    reader.read_exact(&mut last)?;
    let needed = n.saturating_add(usize::from(last[0] == b'\n'));
    let mut found = 0usize;
    let mut end = length;
    let mut block = vec![0u8; 16 * 1024];
    while end > 0 {
        let start = end.saturating_sub(block.len() as u64);
        let count = (end - start) as usize;
        reader.seek(SeekFrom::Start(start))?;
        reader.read_exact(&mut block[..count])?;
        for idx in (0..count).rev() {
            if block[idx] == b'\n' {
                found += 1;
                if found == needed {
                    return Ok(start + idx as u64 + 1);
                }
            }
        }
        end = start;
    }
    Ok(0)
}

fn count_file_lines<R: Read + Seek>(reader: &mut R, length: u64) -> io::Result<(usize, usize)> {
    if length == 0 {
        return Ok((0, 0));
    }
    let newlines = count_newlines(reader, length)?;
    reader.seek(SeekFrom::Start(length - 1))?;
    let mut last = [0u8; 1];
    reader.read_exact(&mut last)?;
    Ok((newlines + usize::from(last[0] != b'\n'), length as usize))
}

fn count_newlines<R: Read + Seek>(reader: &mut R, length: u64) -> io::Result<usize> {
    reader.seek(SeekFrom::Start(0))?;
    let mut remaining = length;
    let mut block = [0u8; 16 * 1024];
    let mut count = 0usize;
    while remaining > 0 {
        let size = remaining.min(block.len() as u64) as usize;
        reader.read_exact(&mut block[..size])?;
        count += block[..size].iter().filter(|&&byte| byte == b'\n').count();
        remaining -= size as u64;
    }
    Ok(count)
}

fn read_binary_prefix<R: Read + Seek>(reader: &mut R) -> io::Result<bool> {
    let position = reader.stream_position()?;
    reader.seek(SeekFrom::Start(0))?;
    let mut prefix = Vec::with_capacity(BINARY_SNIFF_BYTES);
    reader
        .take(BINARY_SNIFF_BYTES as u64)
        .read_to_end(&mut prefix)?;
    reader.seek(SeekFrom::Start(position))?;
    Ok(prefix.contains(&0))
}

/// Read one line into `line`, unless the sampled prefix shows a NUL first: binary
/// input may have no newline for gigabytes. Returns the bytes read and whether binary.
fn read_line_unless_binary<R: BufRead>(
    reader: &mut R,
    line: &mut Vec<u8>,
    previous_bytes: usize,
) -> io::Result<(usize, bool)> {
    let mut read = 0;
    loop {
        let chunk = match reader.fill_buf() {
            Ok(chunk) => chunk,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if chunk.is_empty() {
            return Ok((read, false));
        }
        if prefix_contains_nul(chunk, previous_bytes + read) {
            return Ok((read, true));
        }
        let (used, done) = match chunk.iter().position(|&b| b == b'\n') {
            Some(at) => (at + 1, true),
            None => (chunk.len(), false),
        };
        line.extend_from_slice(&chunk[..used]);
        reader.consume(used);
        read += used;
        if done {
            return Ok((read, false));
        }
    }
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
            missing.push(q);
        } else {
            for r in found {
                if !ranges.contains(&r) {
                    ranges.push(r);
                }
            }
        }
    }

    if ranges.is_empty() {
        // It can still be in the file: a local variable, say, is in no outline
        let mut msg = format!("symbol '{sym}' not found in the outline of '{path}'");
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
                "(use `trm read {argument} -r START-END` or `-s <name>`)"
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
            rows.push(Row::note(String::new(), None));
        }
        rows.push(Row::note(format!("[L{start}-L{end}]"), None));
        let slice = &all_lines[s_idx..e_idx];
        rows.extend(format_raw(slice, start, opts.line_numbers));
    }
    for m in missing {
        let sugg = outline::suggest_symbols(&clean_lines, lang, m, 2);
        if sugg.is_empty() {
            rows.push(Row::footer(format!(
                "[trm: symbol '{m}' not found in the outline]"
            )));
        } else {
            rows.push(Row::footer(format!(
                "[trm: symbol '{m}' not found in the outline — closest: {}]",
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

/// What tells the comments of a range apart, which takes the file from its start.
fn comment_filter(path: &str, opts: &ReadOptions) -> Option<(Language, FilterStrength)> {
    let strength = match opts.mode {
        ReadMode::Minimal => FilterStrength::Minimal,
        ReadMode::Aggressive => FilterStrength::Aggressive,
        _ => return None,
    };
    let lang = Language::detect(path, opts.lang_override.as_deref());
    (lang.comment_style() != CommentStyle::None).then_some((lang, strength))
}

/// A line of output before the limits asked for.
struct Row {
    text: String,
    /// The lines of the file it stands for, if they are known
    lines: Option<(usize, usize)>,
    /// How many of those were left out without a line of their own to say so
    gaps: usize,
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
            gaps: 0,
            cut: 0,
            times: 1,
            kind: RowKind::Text,
        }
    }

    fn note(text: String, lines: Option<(usize, usize)>) -> Self {
        Self {
            lines,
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

fn gaps_notice(rows: &[Row]) -> Option<String> {
    let gaps: usize = rows.iter().map(|row| row.gaps).sum();
    (gaps > 0).then(|| format!("[trm: short-gap omissions: {gaps}]"))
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
    let text: usize = rows.iter().map(|row| row.text.len() + marks(row) + 1).sum();
    text + gaps_notice(rows).map_or(0, |notice| notice.len() + 1)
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
    let gaps = gaps_notice(&rows);
    let mut out: Vec<String> = rows.into_iter().map(|row| row.print(max_chars)).collect();
    out.extend(cut);
    out.extend(gaps);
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
            overlap_bytes: 0,
            config,
        }
        .log();
    }

    Ok(())
}

pub(crate) fn split_lines_preserving_cr(content: &str) -> Vec<&str> {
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

/// Gives whole lines their CR back, which the filter reads them without. `lines` are the
/// file's from line `first` on.
fn restore_cr(items: &mut [FilteredItem], lines: &[&str], first: usize) {
    for item in items {
        if let FilteredItem::Line {
            num,
            text,
            cut: 0,
            times: 1,
        } = item
            && lines[*num - first].ends_with('\r')
        {
            text.push('\r');
        }
    }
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

/// `shown` holds the lines that `items` were read from.
fn format_filtered(
    items: Vec<FilteredItem>,
    shown: std::ops::Range<usize>,
    line_numbers: bool,
) -> Vec<Row> {
    let max_num = items
        .iter()
        .map(|it| match it {
            FilteredItem::Line { num, .. } => *num,
            FilteredItem::Omitted { end, .. } => *end,
        })
        .max()
        .unwrap_or(1);
    let width = digit_width(max_num).max(2);
    let pad = " ".repeat(width);

    let mut rows: Vec<Row> = Vec::with_capacity(items.len());
    // Lines left out before the first row
    let mut leading = 0;
    for item in items {
        rows.push(match item {
            FilteredItem::Line {
                num,
                text,
                cut,
                times,
            } => {
                let text = match (line_numbers, text.is_empty()) {
                    (true, true) => format!("{num:>width$}|"),
                    (true, false) => format!("{num:>width$}| {text}"),
                    (false, _) => text,
                };
                Row {
                    cut,
                    times,
                    ..Row::of_line(text, num)
                }
            }
            FilteredItem::Omitted { start, end } => {
                let count = end - start + 1;
                if count < 3 {
                    match rows.last_mut() {
                        Some(row) => row.gaps += count,
                        None => leading += count,
                    }
                    continue;
                }
                let notice = format!("… ({count} lines omitted: L{start}-L{end})");
                let text = if line_numbers {
                    format!("{pad}| {notice}")
                } else {
                    notice
                };
                Row::note(text, Some((start, end)))
            }
        });
    }
    match rows.first_mut() {
        Some(row) => row.gaps += leading,
        None if leading > 0 => {
            let count = Row {
                gaps: leading,
                ..Row::footer(String::new())
            };
            return gaps_notice(&[count]).map(Row::footer).into_iter().collect();
        }
        None => {}
    }
    // Each row stands for the lines up to the next one, so that a cut names them all
    let mut next = shown.end;
    for row in rows.iter_mut().rev() {
        if let Some((first, last)) = &mut row.lines {
            *last = next - 1;
            next = *first;
        }
    }
    if let Some((first, _)) = rows.first_mut().and_then(|row| row.lines.as_mut()) {
        *first = shown.start;
    }
    rows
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

        let input = scan_range(Cursor::new(data), range, RangeScan::Fingerprint).unwrap();
        assert_eq!(input.total_lines, Some(3));
        assert_eq!(input.bytes, b"two\r\n");
        assert!(input.hash.is_some());
        let input = scan_range(Cursor::new(data), range, RangeScan::Whole).unwrap();
        assert_eq!(input.total_lines, Some(3));
        assert_eq!(input.bytes, data);
    }

    /// A range is filtered as in the whole file, though reading stops as soon as it can.
    #[test]
    fn a_filtered_range_reads_on_only_while_a_comment_does() {
        use FilterStrength::{Aggressive, Minimal};

        struct Unread;
        impl Read for Unread {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("read on"))
            }
        }
        let scan = |reader: &mut dyn BufRead, end, lang, strength| {
            let range = LineRange {
                start: 1,
                end: Some(end),
            };
            scan_range(reader, range, RangeScan::Comments(lang, strength))
        };
        // Nothing after the range is asked for
        for (lang, strength, text) in [
            (Language::Rust, Minimal, "a(); // x\n/* y */\n// z\n"),
            (Language::Python, Minimal, "x = \"\"\"\n# text\n# text\n"),
            (Language::Shell, Aggressive, "cat <<E\n# text\n# text\n"),
            (Language::JavaScript, Minimal, "a();\n// z\nb();\n"),
            // Read as a comment by one kind of SQL only: nothing is left out from there on
            (Language::Sql, Minimal, "/* a\n/* b */\nselect 1;\n"),
        ] {
            let mut reader = BufReader::new(Cursor::new(text).chain(Unread));
            let input = scan(&mut reader, 3, lang, strength).expect(text);
            assert_eq!(input.bytes, text.as_bytes());
            assert_eq!(input.total_lines, None);
        }
        // Read on to line 6 for the first comment, and no further for the one there
        for (lang, strength, text) in [
            (
                Language::Rust,
                Minimal,
                "a();\nb();\n/* c\n*/\nd();\n/* e\n",
            ),
            (
                Language::JavaScript,
                Minimal,
                "a();\nb();\n// c\nd();\ne();\n// f\n",
            ),
            (
                Language::Python,
                Aggressive,
                "a()\nb()\n\"\"\"c\n\"\"\"\nd()\n'''e\n",
            ),
        ] {
            let mut reader = BufReader::new(Cursor::new(text).chain(Unread));
            let input = scan(&mut reader, 3, lang, strength).expect(text);
            assert_eq!(input.bytes, text.as_bytes());
        }
        for (lang, text) in [
            (
                Language::Rust,
                "/* a\n b\n*/ x();\ny(); /* c\n\n d */\n/*\n e\n*/\n// f\nz();\n/* g\n h\n i",
            ),
            (
                Language::TypeScript,
                "<p>\n// a\n</p>\n  x();\n// b\n\n// c\n</p>\n// d\ny();\n/* e\n// f\n*/\n</b>\n// g",
            ),
            (
                Language::TypeScript,
                "const a = <p>\n  1 // a\n  {b.map((c) => (\n    <i>c</i>\n  ))}\n  // d\n  e,\n  /* f */\n  <b/>\n</p>;\n// g",
            ),
            (
                Language::Go,
                "a()\n// b\n\n/*\n c\n\n d\n*/\nimport \"C\"\n// e\n// f\n\"C\"\n// g",
            ),
            (
                Language::Python,
                "x = f\"\"\"{g(\"\"\"#a\n# b\n\"\"\")}\n# c\n\"\"\"\n# d\ny = f(\n\"\"\"e\"\"\"\n# f\ndef h():\n  \"\"\"i\"\"\"",
            ),
            (
                Language::Python,
                "def f():\n    \"\"\"a\n    # b\n\n    c\"\"\"\n    x = 1 # d\n    '''e\n    f''' + g\n# h\n'''i\nj",
            ),
            (
                Language::Sql,
                "-- a\nselect 1; /* b\n c\n*/\n/* d\n*/ select '\n-- e\n';\n/* f\n g",
            ),
        ] {
            let all: Vec<&str> = text.lines().collect();
            for strength in [Minimal, Aggressive] {
                for end in 1..=all.len() {
                    let mut reader = BufReader::with_capacity(5, Cursor::new(text));
                    let input = scan(&mut reader, end, lang, strength).unwrap();
                    let read = String::from_utf8(input.bytes).unwrap();
                    let some: Vec<&str> = read.lines().collect();
                    let shown =
                        |lines: &[&str]| filter::filter_lines(lines, 1, 1..end + 1, lang, strength);
                    assert_eq!(shown(&some), shown(&all), "{lang:?} {strength:?} 1-{end}");
                }
            }
        }
    }

    #[test]
    fn binary_input_stops_range_head_and_tail_reads_early() {
        let zeros = vec![0u8; 100_000];
        let range = LineRange {
            start: 1,
            end: Some(5),
        };
        for scan in [
            RangeScan::Selected,
            RangeScan::Whole,
            RangeScan::Fingerprint,
        ] {
            let input = scan_range(Cursor::new(&zeros), range, scan).unwrap();
            assert!(input.binary);
            assert_eq!(input.total_lines, None);
            assert!(
                input.bytes.len() < BINARY_SNIFF_BYTES,
                "{}",
                input.bytes.len()
            );
        }
        let head = read_head(&mut Cursor::new(&zeros), 5).unwrap();
        assert!(head.binary && head.lines.is_empty());
        let tail = read_tail_stream(&mut Cursor::new(&zeros), 5).unwrap();
        assert!(tail.binary && tail.lines.is_empty());
        // A NUL past the sampled prefix is not binary
        let mut late = b"a\n".repeat(5000);
        late.push(0);
        assert!(!read_head(&mut Cursor::new(&late), 2).unwrap().binary);
    }

    #[test]
    fn head_reader_stops_after_requested_lines_and_keeps_their_bytes() {
        let input = Cursor::new(b"one\r\nbad\xff\nlast".to_vec());
        let mut reader = io::BufReader::with_capacity(1, input);

        let slice = read_head(&mut reader, 2).unwrap();

        assert_eq!(slice.lines, [&b"one\r\n"[..], b"bad\xff\n"]);
        assert_eq!(slice.total_lines, None);
        assert_eq!(reader.into_inner().position(), 10);
    }

    #[test]
    fn tail_stream_keeps_last_lines_and_counts_trailing_newline_correctly() {
        let input = Cursor::new(b"one\r\nbad\xff\nlast\n".to_vec());
        let mut reader = io::BufReader::new(input);

        let slice = read_tail_stream(&mut reader, 2).unwrap();

        assert_eq!(slice.lines, [&b"bad\xff\n"[..], b"last\n"]);
        assert_eq!(slice.total_lines, Some(3));
        assert_eq!(slice.start_line, 2);
    }

    #[test]
    fn tail_file_scan_handles_zero_lines_and_missing_final_newline() {
        let mut input = Cursor::new(b"one\ntwo\nlast".to_vec());

        let slice = read_tail_file(&mut input, 1, true).unwrap();

        assert_eq!(slice.lines, [b"last"]);
        assert_eq!(slice.total_lines, Some(3));
        assert_eq!(slice.start_line, 3);

        let mut empty = Cursor::new(Vec::<u8>::new());
        let slice = read_tail_file(&mut empty, 5, false).unwrap();
        assert!(slice.lines.is_empty());
        assert_eq!(slice.total_lines, Some(0));

        let mut nonempty = Cursor::new(b"one\ntwo\nlast".to_vec());
        let slice = read_tail_file(&mut nonempty, 0, false).unwrap();
        assert!(slice.lines.is_empty());
        assert_eq!(slice.total_lines, Some(3));

        let mut unknown = Cursor::new(b"one\ntwo\nlast".to_vec());
        let slice = read_tail_file(&mut unknown, 1, false).unwrap();
        assert_eq!(slice.total_lines, None);
    }

    #[test]
    fn tail_file_scan_finds_slice_across_block_boundary() {
        let mut contents = b"x\n".repeat(20_000);
        contents.extend_from_slice(b"last one\r\nlast two");
        let mut input = Cursor::new(contents);

        let slice = read_tail_file(&mut input, 2, false).unwrap();

        assert_eq!(slice.lines, [&b"last one\r\n"[..], b"last two"]);
        assert_eq!(slice.total_lines, None);
    }

    #[test]
    fn zero_head_does_not_consume_the_stream() {
        let input = Cursor::new(b"one\ntwo".to_vec());
        let mut reader = io::BufReader::with_capacity(1, input);

        let slice = read_head(&mut reader, 0).unwrap();

        assert!(slice.lines.is_empty());
        assert_eq!(reader.into_inner().position(), 0);
    }
}
