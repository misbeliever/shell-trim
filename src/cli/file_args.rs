use super::{Command, LineRange, NativeOptions, ReadMode, ReadOptions};

pub(super) fn expand_home_path(path: &str) -> String {
    expand_home_path_with_home(path, std::env::var("HOME").ok().as_deref())
}

pub(super) fn expand_home_path_with_home(path: &str, home: Option<&str>) -> String {
    let Some(home) = home.filter(|home| !home.is_empty()) else {
        return path.to_string();
    };
    if path == "~" {
        home.to_string()
    } else if path.starts_with("~/") {
        format!("{home}{}", &path[1..])
    } else {
        path.to_string()
    }
}

fn expand_home_paths(paths: Vec<String>) -> Vec<String> {
    paths.iter().map(|path| expand_home_path(path)).collect()
}

pub(super) fn parse_read(args: &[String]) -> Result<Command, String> {
    let mut paths: Vec<String> = Vec::new();
    let mut mode = ReadMode::Auto;
    let mut ranges: Vec<LineRange> = Vec::new();
    let mut symbols: Vec<String> = Vec::new();
    let mut head: Option<usize> = None;
    let mut tail: Option<usize> = None;
    let mut max_lines: Option<usize> = None;
    let mut max_chars: Option<usize> = None;
    let mut line_numbers = false;
    let mut lang_override: Option<String> = None;
    let mut log_stats = true;
    let mut delta = false;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-h" | "--help" => return Ok(Command::Help),
            "-m" | "--mode" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for --mode")?;
                mode = ReadMode::parse(v)?;
            }
            "--raw" | "--all" => mode = ReadMode::Raw,
            "--delta" => delta = true,
            "--minimal" => mode = ReadMode::Minimal,
            "--outline" | "--symbols" => mode = ReadMode::Outline,
            "--aggressive" => mode = ReadMode::Aggressive,
            "-r" | "--range" | "--lines" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for --range")?;
                ranges.push(LineRange::parse(v)?);
            }
            "-s" | "--symbol" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for --symbol")?;
                if v.trim().is_empty() {
                    return Err("--symbol cannot be empty".into());
                }
                symbols.push(v.clone());
            }
            "-H" | "--head" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for --head")?;
                let n: usize = v.parse().map_err(|_| format!("invalid --head '{v}'"))?;
                if n == 0 {
                    return Err("--head must be >= 1".into());
                }
                head = Some(n);
            }
            "-T" | "--tail" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for --tail")?;
                let n: usize = v.parse().map_err(|_| format!("invalid --tail '{v}'"))?;
                if n == 0 {
                    return Err("--tail must be >= 1".into());
                }
                tail = Some(n);
            }
            "-n" | "--max-lines" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for --max-lines")?;
                let n: usize = v
                    .parse()
                    .map_err(|_| format!("invalid --max-lines '{v}'"))?;
                max_lines = Some(n);
            }
            "-c" | "--max-chars" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for --max-chars")?;
                let n: usize = v
                    .parse()
                    .map_err(|_| format!("invalid --max-chars '{v}'"))?;
                if n < 10 {
                    return Err("--max-chars must be >= 10".into());
                }
                max_chars = Some(n);
            }
            "-L" | "--line-numbers" => line_numbers = true,
            "-N" | "--no-line-numbers" => line_numbers = false,
            "-l" | "--lang" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for --lang")?;
                lang_override = Some(v.clone());
            }
            "--no-stats" => log_stats = false,
            "-" => paths.push("-".into()),
            "--" => {
                paths.extend_from_slice(&args[i + 1..]);
                break;
            }
            s if s.starts_with("--mode=") => {
                mode = ReadMode::parse(&s["--mode=".len()..])?;
            }
            s if s.starts_with("--range=") => {
                ranges.push(LineRange::parse(&s["--range=".len()..])?);
            }
            s if s.starts_with("--symbol=") => {
                let v = &s["--symbol=".len()..];
                if v.trim().is_empty() {
                    return Err("--symbol cannot be empty".into());
                }
                symbols.push(v.to_string());
            }
            s if s.starts_with("--head=") => {
                let v = &s["--head=".len()..];
                let n: usize = v.parse().map_err(|_| format!("invalid --head '{v}'"))?;
                if n == 0 {
                    return Err("--head must be >= 1".into());
                }
                head = Some(n);
            }
            s if s.starts_with("--tail=") => {
                let v = &s["--tail=".len()..];
                let n: usize = v.parse().map_err(|_| format!("invalid --tail '{v}'"))?;
                if n == 0 {
                    return Err("--tail must be >= 1".into());
                }
                tail = Some(n);
            }
            s if s.starts_with("--max-lines=") => {
                let v = &s["--max-lines=".len()..];
                max_lines = Some(
                    v.parse()
                        .map_err(|_| format!("invalid --max-lines '{v}'"))?,
                );
            }
            s if s.starts_with("--max-chars=") => {
                let v = &s["--max-chars=".len()..];
                let n: usize = v
                    .parse()
                    .map_err(|_| format!("invalid --max-chars '{v}'"))?;
                if n < 10 {
                    return Err("--max-chars must be >= 10".into());
                }
                max_chars = Some(n);
            }
            s if s.starts_with("--lang=") => {
                lang_override = Some(s["--lang=".len()..].to_string());
            }
            s if s.starts_with('-') => {
                return Err(format!("unknown option '{s}'"));
            }
            s => paths.push(s.to_string()),
        }
        i += 1;
    }

    let selectors = usize::from(!ranges.is_empty())
        + usize::from(!symbols.is_empty())
        + usize::from(head.is_some())
        + usize::from(tail.is_some());
    if selectors > 1 {
        return Err("cannot combine --range, --symbol, --head, and --tail".into());
    }

    if paths.is_empty() {
        return Err("missing <file> argument".into());
    }
    if paths.len() > 1 && !ranges.is_empty() {
        return Err("--range can only be used with a single file".into());
    }
    if ranges.len() > 1 && paths[0] == "-" {
        return Err(
            "a pipe or standard input can be read once: ask for one --range that holds them all"
                .into(),
        );
    }
    let mut ranges = ranges.into_iter();

    Ok(Command::Read(ReadOptions {
        paths: expand_home_paths(paths),
        mode,
        range: ranges.next(),
        more_ranges: ranges.collect(),
        // One `-s` takes several names this way
        symbol: (!symbols.is_empty()).then(|| symbols.join(",")),
        head,
        tail,
        max_lines,
        max_chars,
        line_numbers,
        lang_override,
        log_stats,
        delta,
    }))
}

/// Splits at the first `--`: options and trm flags come before it, files after.
fn split_at_double_dash(args: &[String]) -> (&[String], &[String]) {
    match args.iter().position(|a| a == "--") {
        Some(i) => (&args[..i], &args[i + 1..]),
        None => (args, &[]),
    }
}

/// The real `cat` with all its own flags; trm's are dropped.
pub(super) fn native_cat(
    args: &[String],
    slice: Option<(String, Option<String>)>,
    raw_requested: bool,
) -> Command {
    let (flags, _) = split_at_double_dash(args);
    let own = flags
        .iter()
        .filter(|a| !HEAD_TAIL_TRM_FLAGS.contains(&a.as_str()))
        .cloned();
    let rest = args[flags.len()..].iter().cloned();
    Command::Native(NativeOptions {
        program: "cat",
        args: own.chain(rest).map(|a| expand_home_path(&a)).collect(),
        slice,
        raw_requested,
    })
}

/// `cat` is exact: the real tool with all its own flags. Shortening belongs to
/// `trm read`. A single file is also copied through trm to record its size.
pub(super) fn parse_cat_alias(args: &[String]) -> Result<Command, String> {
    let (flags, files) = split_at_double_dash(args);
    let operands: Vec<&String> = flags
        .iter()
        .filter(|a| *a == "-" || !a.starts_with('-'))
        .chain(files)
        .collect();
    let slice = match operands[..] {
        [path] if !flags.iter().any(|a| a == "--no-stats") => Some((expand_home_path(path), None)),
        _ => None,
    };
    // cat has no option that takes a value, so these are always trm's
    let raw = flags.iter().any(|a| a == "--raw" || a == "--all");
    Ok(native_cat(args, slice, raw))
}

pub(crate) fn is_follow_flag(arg: &str) -> bool {
    arg.starts_with("--follow")
        || (arg.starts_with('-') && !arg.starts_with("--") && arg.contains(['f', 'F']))
}

/// A form trm fully understands, so it knows which arguments are files.
struct SimpleSlice {
    /// Positions of the file operands in the arguments
    files: Vec<usize>,
    range: String,
}

/// The real tool. trm takes its own flags from the start of the command, and from
/// elsewhere only in a form it understands: anywhere else they may be an option's value.
fn native_command(
    program: &'static str,
    args: &[String],
    trm_flags: &[&str],
    simple: Option<SimpleSlice>,
) -> Result<Command, String> {
    let (flags, _) = split_at_double_dash(args);
    let is_trm = |a: &String| trm_flags.contains(&a.as_str());
    let leading = flags.iter().take_while(|a| is_trm(a)).count();
    let files = simple.as_ref().map_or(&[][..], |s| &s.files);
    let mut native = Vec::with_capacity(args.len());
    let mut log_stats = true;
    for (i, a) in args.iter().enumerate() {
        if i < flags.len() && is_trm(a) && (i < leading || simple.is_some()) {
            log_stats &= a != "--no-stats";
        } else if files.contains(&i) {
            native.push(expand_home_path(a));
        } else {
            native.push(a.clone());
        }
    }
    let slice = simple
        .as_ref()
        .filter(|s| log_stats && s.files.len() <= 1)
        .map(|s| {
            let path = s
                .files
                .first()
                .map_or("-".into(), |&i| expand_home_path(&args[i]));
            (path, Some(s.range.clone()))
        });
    Ok(Command::Native(NativeOptions {
        program,
        args: native,
        slice,
        raw_requested: false,
    }))
}

/// A plain positive number: `+8`, `-2` and `0` mean something else to head and tail.
fn line_number(s: &str) -> Option<usize> {
    s.bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| s.parse().ok())
        .flatten()
        .filter(|&n| n > 0)
}

/// trm's flags on `head` and `tail`: these slices are always exact.
const HEAD_TAIL_TRM_FLAGS: &[&str] = &["--no-stats", "--raw", "--all"];

/// The form `-n N`, `-nN` or `-N` followed by files; `None` for anything else.
fn head_tail_slice(args: &[String], is_tail: bool) -> Option<SimpleSlice> {
    let (flags, _) = split_at_double_dash(args);
    let mut files = Vec::new();
    let mut count: usize = 10;
    let mut flags_iter = flags.iter().map(String::as_str).enumerate();
    while let Some((i, a)) = flags_iter.next() {
        let number = match a {
            _ if HEAD_TAIL_TRM_FLAGS.contains(&a) => continue,
            "-n" | "--lines" => flags_iter.next().map(|(_, n)| n),
            _ if a.starts_with("-n") => Some(&a[2..]),
            _ if a.starts_with('-') && a != "-" => Some(&a[1..]),
            _ => {
                files.push(i);
                continue;
            }
        };
        count = number.and_then(line_number)?;
    }
    files.extend(flags.len() + 1..args.len());
    let range = if is_tail {
        format!("tail:{count}")
    } else {
        format!("1-{count}")
    };
    Some(SimpleSlice { files, range })
}

pub(super) fn parse_head_tail_alias(args: &[String], is_tail: bool) -> Result<Command, String> {
    native_command(
        if is_tail { "tail" } else { "head" },
        args,
        HEAD_TAIL_TRM_FLAGS,
        head_tail_slice(args, is_tail),
    )
}

/// `42p`, `880,960p` or `100,$p`.
fn sed_print_range(expr: &str) -> Option<LineRange> {
    let body = expr.strip_suffix('p')?;
    let (start, end) = match body.split_once(',') {
        Some((a, "$")) => (line_number(a)?, None),
        Some((a, b)) => (line_number(a)?, Some(line_number(b)?)),
        None => {
            let n = line_number(body)?;
            (n, Some(n))
        }
    };
    end.is_none_or(|end| end >= start)
        .then_some(LineRange { start, end })
}

/// The form `-n <range>p <file>`.
fn sed_slice(args: &[String]) -> Option<SimpleSlice> {
    let end = split_at_double_dash(args).0.len();
    let words: Vec<(usize, &str)> = args
        .iter()
        .map(String::as_str)
        .enumerate()
        .filter(|&(i, a)| i > end || (i < end && a != "--no-stats"))
        .collect();
    let [(_, "-n"), (_, expr), (file, path)] = words[..] else {
        return None;
    };
    // Before `--`, a word starting with `-` is an option, not the file
    if file < end && path.starts_with('-') && path != "-" {
        return None;
    }
    Some(SimpleSlice {
        files: vec![file],
        range: sed_print_range(expr)?.format(),
    })
}

pub(super) fn parse_sed_alias(args: &[String]) -> Result<Command, String> {
    native_command("sed", args, &["--no-stats"], sed_slice(args))
}
