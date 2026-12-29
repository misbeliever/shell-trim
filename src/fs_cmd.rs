use std::ffi::OsStr;
use std::io::IsTerminal;
use std::process::{Command, ExitCode};

use crate::cli::ExecTrimOptions;
use crate::wrap::{Mode, Tool};

const MAX_LS_ITEMS: usize = 80;
const MAX_FIND_ITEMS: usize = 80;

/// Build and git folders: a list of paths that is too long loses these first.
const NOISY_DIRS: &[&str] = &[
    ".git",
    ".build",
    "node_modules",
    "target",
    "DerivedData",
    ".next",
    "__pycache__",
    ".venv",
    "dist",
];

pub fn run_ls(opts: &ExecTrimOptions) -> Result<ExitCode, String> {
    let tool = fs_tool("ls", opts);
    let Some((long, dir)) = compact_ls_form(&opts.args).filter(|_| !opts.raw) else {
        // `ls` itself, on the caller's terminal
        return tool.passthrough();
    };
    // On a terminal `ls` prints `?` for what would control it. In a pipe, as here, it does not
    if std::io::stdout().is_terminal()
        && holds_name(dir, |name| {
            name.to_str()
                .is_none_or(|name| name.contains(char::is_control))
        })
    {
        return tool.passthrough();
    }
    tool.run(Mode::Stdout, |output| {
        // Decoding would change a name that is not UTF-8
        let raw = std::str::from_utf8(&output.stdout).ok()?;
        // Color codes are not part of a name, and a newline in a name looks like two
        if raw.contains('\u{1b}')
            || holds_name(dir, |name| name.as_encoded_bytes().contains(&b'\n'))
        {
            return None;
        }
        if long {
            compact_ls_long(raw, opts.all)
        } else {
            Some(compact_ls_plain(raw, opts.all))
        }
    })
}

/// Whether `trm ls` shortens this listing, as far as its arguments tell. Without `-l` it
/// only shortens a folder of more than `MAX_LS_ITEMS` names, which they do not.
pub(crate) fn shortens_ls(args: &[String]) -> bool {
    ls_form(args).is_some_and(|(long, _)| long)
}

/// Whether `trm ls` may shorten this listing: any `shortens_ls`, or a folder of more than
/// `MAX_LS_ITEMS` names.
pub(crate) fn may_shorten_ls(args: &[String]) -> bool {
    ls_form(args).is_some()
}

/// Whether `trm find` shortens the output of this search, as far as its arguments tell.
pub(crate) fn shortens_find(args: &[String]) -> bool {
    print0_args(args).is_some()
}

fn compact_ls_form(args: &[String]) -> Option<(bool, &str)> {
    let (long, dir) = ls_form(args)?;
    // A file, or a link to a directory, lists differently
    if let Some(dir) = dir
        && !std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir())
    {
        return None;
    }
    Some((long, dir.unwrap_or(".")))
}

/// `(long listing, directory)` for the forms that are shortened: one directory at
/// most, with `-l`, `-a`, `-h` and their clusters, or without `-l`, `-a` and `-1`.
fn ls_form(args: &[String]) -> Option<(bool, Option<&str>)> {
    let mut flags = String::new();
    let mut dir = None;
    for arg in args {
        // `ls` may read anything after a path as another path
        if dir.is_some() {
            return None;
        }
        match arg.strip_prefix('-') {
            Some(cluster) if !cluster.is_empty() && cluster.chars().all(|c| "lah1".contains(c)) => {
                flags.push_str(cluster);
            }
            Some(_) => return None,
            None => dir = Some(arg.as_str()),
        }
    }
    let long = flags.contains('l');
    if flags.contains(if long { '1' } else { 'h' }) {
        return None;
    }
    Some((long, dir))
}

fn holds_name(dir: &str, such: impl Fn(&OsStr) -> bool) -> bool {
    std::fs::read_dir(dir)
        .is_ok_and(|entries| entries.flatten().any(|entry| such(&entry.file_name())))
}

fn fs_tool<'a>(program: &'a str, opts: &'a ExecTrimOptions) -> Tool<'a> {
    let mut command = Command::new(program);
    command.args(&opts.args);
    Tool {
        program,
        command,
        opts,
        event: Some(("fs", format_fs_key(program, &opts.args), "fs")),
    }
}

/// The size and the untouched name of one `ls -l` line:
/// `perms links owner group size month day time-or-year name`.
/// `None` unless every column is recognized, so the name's start is certain.
fn parse_ls_line(line: &str) -> Option<(char, &str, &str)> {
    let mut rest = line;
    let mut columns = [""; 8];
    for column in &mut columns {
        rest = rest.trim_start_matches(' ');
        let end = rest.find(' ')?;
        (*column, rest) = rest.split_at(end);
    }
    // Exactly one space ends the time or year: any more belong to the name
    let name = rest.strip_prefix(' ')?;
    let [perms, links, _owner, _group, size, month, day, time] = columns;

    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let kind = perms.chars().next()?;
    let permissions = perms.get(1..10)?;
    // Without the type column a link, pipe or socket would read like a file
    let perms_ok = "-d".contains(kind)
        && permissions.chars().all(|c| "rwxsStT-".contains(c))
        && matches!(&perms[10..], "" | "@" | "+" | ".");
    // `-h` adds a unit: `0B`, `1.4K`, `12Mi`
    let number = size.trim_end_matches(|c: char| "BKMGTPEi".contains(c));
    let size_ok = size.len() - number.len() <= 2 && number.split('.').all(digits);
    let month_ok = month.len() == 3 && month.bytes().all(|b| b.is_ascii_alphabetic());
    let time_ok = match time.split_once(':') {
        Some((hour, minute)) => digits(hour) && digits(minute),
        None => time.len() == 4 && digits(time),
    };
    (perms_ok && digits(links) && size_ok && month_ok && digits(day) && time_ok && !name.is_empty())
        .then_some((kind, size, name))
}

/// Folders and files with their sizes, and a notice of what is left out, or `None` if any
/// line is not understood.
pub fn compact_ls_long(raw: &str, show_all: bool) -> Option<String> {
    let mut dirs: Vec<String> = Vec::new();
    let mut files: Vec<String> = Vec::new();
    let mut total_seen = 0usize;

    // Only the newline is `ls`'s: a carriage return belongs to the name
    for (index, line) in raw.split_terminator('\n').enumerate() {
        if index == 0 && line.starts_with("total ") {
            continue;
        }
        let (kind, size, name) = parse_ls_line(line)?;
        if name == "." || name == ".." {
            continue;
        }
        total_seen += 1;
        let name = quote_ls_name(name);
        if kind == 'd' {
            dirs.push(format!("{name}/"));
        } else {
            // As `ls` gave it: a rounded or missing size would look like another file's
            files.push(format!("{name} ({size})"));
        }
    }

    (total_seen > 0).then(|| {
        format_ls_groups(&dirs, &files, show_all)
            + "[trm: permissions, owners and dates left out — pass --raw to see them]\n"
    })
}

/// Quoted and escaped if the name could be misread in a grouped line: edge or double
/// spaces and `, ` look like separators, ` (` like a size or an omission count.
fn quote_ls_name(name: &str) -> String {
    let marks = ["  ", ", ", " (", "\"", "\\"];
    if name.starts_with([' ', '('])
        || name.ends_with(' ')
        || marks.iter().any(|mark| name.contains(mark))
        || name.chars().any(char::is_control)
    {
        format!("{name:?}")
    } else {
        name.to_string()
    }
}

pub fn compact_ls_plain(raw: &str, show_all: bool) -> String {
    let entries: Vec<&str> = raw.split_terminator('\n').collect();
    let cap = if show_all { usize::MAX } else { MAX_LS_ITEMS };
    if entries.len() <= cap {
        return raw.to_string();
    }
    let mut out = entries[..cap].join("\n");
    out.push_str(&format!(
        "\n[trm: +{} more entries — pass --all]\n",
        entries.len() - cap
    ));
    out
}

fn format_ls_groups(dirs: &[String], files: &[String], show_all: bool) -> String {
    let cap = if show_all { usize::MAX } else { MAX_LS_ITEMS };
    let mut budget = cap;
    let mut out = String::new();
    for (label, names, separator) in [("dirs", dirs, "  "), ("files", files, ", ")] {
        if names.is_empty() {
            continue;
        }
        let take = names.len().min(budget);
        budget -= take;
        let mut shown: Vec<String> = names[..take].to_vec();
        if names.len() > take {
            shown.push(format!("… (+{} more — pass --all)", names.len() - take));
        }
        out.push_str(&format!(
            "{label} ({}): {}\n",
            names.len(),
            shown.join(separator)
        ));
    }
    out
}

pub fn run_find(opts: &ExecTrimOptions) -> Result<ExitCode, String> {
    let mut tool = fs_tool("find", opts);
    let Some(args) = print0_args(&opts.args).filter(|_| !opts.raw) else {
        // Output of any other form may not be a list of paths. Only a trm flag that
        // reached find needs its stderr captured, for the hint
        if opts
            .args
            .iter()
            .any(|a| crate::cli::TRM_FLAGS.contains(&a.as_str()))
        {
            return tool.run(Mode::Stdout, |_| None);
        }
        return tool.passthrough();
    };
    tool.command = Command::new("find");
    tool.command.args(args);
    tool.run(Mode::Records, |output| {
        // Decoding would change a name that is not UTF-8: keep the native bytes
        let records = std::str::from_utf8(&output.stdout).ok()?;
        let asked = asks_for_build_dirs(&opts.args);
        Some(compact_find_output(records, opts.all, asked))
    })
}

/// The same search with NUL-ended paths, so a newline in a name is not a separator.
/// `None` unless every argument is understood and the only output is the paths.
fn print0_args(args: &[String]) -> Option<Vec<String>> {
    let is_option = |a: &String| {
        matches!(
            a.as_str(),
            "-H" | "-L" | "-P" | "-E" | "-X" | "-d" | "-s" | "-x"
        )
    };
    let paths_start = args.iter().take_while(|a| is_option(a)).count();
    let paths = args[paths_start..]
        .iter()
        .take_while(|a| !a.starts_with(['-', '!', '(', ')']))
        .count();
    if paths == 0 {
        return None;
    }
    let start = paths_start + paths;
    // Global options at the front stay outside any parentheses
    let mut globals_end = start;
    let mut globals_leading = true;
    let mut late_global = false;
    let mut has_or = false;
    let mut depth = 0usize;
    let mut need_operand = false;
    let mut i = start;
    while i < args.len() {
        let arg = args[i].as_str();
        let (is_global, values) = match arg {
            "-maxdepth" | "-mindepth" => (true, 1),
            "-xdev" | "-mount" => (true, 0),
            "-name" | "-iname" | "-path" | "-ipath" | "-wholename" | "-iwholename" | "-regex"
            | "-iregex" | "-lname" | "-ilname" | "-type" | "-size" | "-mtime" | "-mmin"
            | "-atime" | "-amin" | "-ctime" | "-cmin" | "-newer" | "-anewer" | "-cnewer"
            | "-user" | "-group" | "-uid" | "-gid" | "-perm" | "-links" | "-inum" | "-samefile" => {
                (false, 1)
            }
            "-empty" | "-readable" | "-writable" | "-executable" | "-nouser" | "-nogroup"
            | "-prune" | "-true" | "-false" => (false, 0),
            "!" | "-not" => {
                need_operand = true;
                globals_leading = false;
                i += 1;
                continue;
            }
            // After global options alone, parentheses would put it first in them
            "-a" | "-and" | "-o" | "-or" if !need_operand && !globals_leading => {
                has_or |= matches!(arg, "-o" | "-or");
                need_operand = true;
                globals_leading = false;
                i += 1;
                continue;
            }
            "(" => {
                depth += 1;
                need_operand = true;
                globals_leading = false;
                i += 1;
                continue;
            }
            ")" if !need_operand => {
                depth = depth.checked_sub(1)?;
                i += 1;
                continue;
            }
            _ => return None,
        };
        let next = i + 1 + values;
        if next > args.len() {
            return None;
        }
        if is_global && globals_leading {
            globals_end = next;
        } else {
            globals_leading = false;
            late_global |= is_global;
        }
        need_operand = false;
        i = next;
    }
    if need_operand || depth != 0 || (has_or && late_global) {
        return None;
    }

    let mut out = args.to_vec();
    // `-print0` binds tighter than `-o`: without parentheses it would join one branch
    if has_or {
        out.insert(globals_end, "(".to_string());
        out.push(")".to_string());
    }
    out.push("-print0".to_string());
    Some(out)
}

fn compact_find_output(raw: &str, show_all: bool, build_dirs_too: bool) -> String {
    // Folder, name and number of build folders on the path
    let mut paths: Vec<(String, String, usize)> = Vec::new();
    for line in raw.split_terminator('\0') {
        // Split the text itself: a path library would drop `/.` and trailing slashes
        let (dir, name) = match line.rsplit_once('/') {
            Some((dir, name)) if !name.is_empty() => (dir, name),
            _ => (".", line),
        };
        let build_dirs = line.split('/').filter(|d| NOISY_DIRS.contains(d)).count();
        paths.push((quote_name(dir), quote_name(name), build_dirs));
    }

    let cap = if show_all { usize::MAX } else { MAX_FIND_ITEMS };
    paths.sort_by(|a, b| a.0.cmp(&b.0));
    // Build output is not to fill a long list, unless it is wanted or all there is
    let own = paths
        .iter()
        .filter(|(_, _, build_dirs)| *build_dirs == 0)
        .count();
    let leaves_out = !build_dirs_too && own > 0 && paths.len() > cap;
    let left_out = if leaves_out { paths.len() - own } else { 0 };
    if left_out > 0 {
        paths.retain(|(_, _, build_dirs)| *build_dirs == 0);
    }
    let mut by_priority: Vec<usize> = (0..paths.len()).collect();
    by_priority.sort_by_key(|&i| paths[i].2);
    let mut shown = vec![false; paths.len()];
    for i in by_priority.into_iter().take(cap) {
        shown[i] = true;
    }

    let mut out = String::new();
    let mut hidden_files = 0usize;
    let mut hidden_dirs = 0usize;
    let mut shown = shown.into_iter();

    for group in paths.chunk_by(|a, b| a.0 == b.0) {
        let names: Vec<&str> = group
            .iter()
            .zip(shown.by_ref())
            .filter_map(|((_, name, _), shown)| shown.then_some(name.as_str()))
            .collect();
        let rem = group.len() - names.len();
        hidden_files += rem;
        hidden_dirs += usize::from(rem > 0);
        if names.is_empty() {
            continue;
        }
        out.push_str(&group[0].0);
        out.push_str("/ ");
        out.push_str(&names.join(", "));
        if rem > 0 {
            out.push_str(&format!(" (+{rem} more)"));
        }
        out.push('\n');
    }

    let mut hidden = Vec::new();
    if hidden_files > 0 {
        let order = if paths.iter().any(|(_, _, build_dirs)| *build_dirs > 0) {
            ", cut from folders like target, node_modules or .git first, then from the end"
        } else {
            ""
        };
        hidden.push(format!("+{hidden_files} more in {hidden_dirs} dirs{order}"));
    }
    if left_out > 0 {
        let named = |dir: &&&str| raw.split(['/', '\0']).any(|part| part == **dir);
        let dirs: Vec<&str> = NOISY_DIRS.iter().filter(named).copied().collect();
        hidden.push(format!("+{left_out} more in {}", dirs.join(" and ")));
    }
    if !hidden.is_empty() {
        let hidden = hidden.join(", ");
        out.push_str(&format!("[trm: {hidden} — pass --all to show all paths]\n"));
    }

    out
}

fn format_fs_key(cmd: &str, args: &[String]) -> String {
    if args.is_empty() {
        return cmd.to_string();
    }
    let joined = args.join(" ");
    let mut s = format!("{cmd}:{joined}");
    if s.len() > 80 {
        let mut end = 79;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s.push('…');
    }
    s
}

/// Quoted and escaped if the name could be misread in grouped output: a newline splits
/// it, `, ` and `(+` look like the separator and the omission marker, and a `"` or `\`
/// could match another name's quoted form.
pub(crate) fn quote_name(name: &str) -> String {
    let marks = name.contains(", ") || name.contains(" (+") || name.starts_with("(+");
    if marks || name.contains(['\n', '"', '\\']) {
        format!("{name:?}")
    } else {
        name.to_string()
    }
}

/// Whether a path or a pattern such as `*/target/*` or `.*/target.*` names such a folder,
/// which `targeting` and `target.rs` do not.
fn names_build_dir(arg: &str) -> bool {
    let in_name = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-');
    NOISY_DIRS.iter().any(|dir| {
        arg.match_indices(dir).any(|(at, _)| {
            let after = arg[at + dir.len()..].trim_start_matches('.');
            !arg[..at].ends_with(in_name) && !after.starts_with(in_name)
        })
    })
}

/// Whether a search wants what is in build folders: it starts in one or a pattern names one.
/// What comes after `!` or before `-prune -o` is left out instead.
fn asks_for_build_dirs(args: &[String]) -> bool {
    let is_test = |arg: &str| arg.starts_with(['-', '!', '(', ')']);
    let paths = args.iter().skip_while(|arg| arg.starts_with('-'));
    let mut asked = paths
        .take_while(|arg| !is_test(arg))
        .any(|path| names_build_dir(path));
    let mut args = args.iter().map(String::as_str).peekable();
    let (mut depth, mut named) = (0usize, false);
    while let Some(arg) = args.next() {
        match arg {
            "!" | "-not" => {
                let mut open = usize::from(args.next() == Some("("));
                while open > 0 {
                    match args.next() {
                        Some("(") => open += 1,
                        Some(")") => open -= 1,
                        Some(_) => {}
                        None => break,
                    }
                }
                args.next_if(|value| !is_test(value));
            }
            "-prune" => {
                // `( -path ./dist -prune ) -o …`
                let next = args.clone().find(|next| !matches!(*next, ")" | "-false"));
                named &= !matches!(next, Some("-o" | "-or"));
            }
            "-o" | "-or" if depth == 0 => asked |= std::mem::take(&mut named),
            "(" => depth += 1,
            ")" => depth = depth.saturating_sub(1),
            arg => named |= names_build_dir(arg),
        }
    }
    asked || named
}

pub(crate) fn is_noisy_path(path: &str) -> bool {
    path.split('/').any(|seg| NOISY_DIRS.contains(&seg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compacts_ls_long_and_says_what_is_left_out() {
        let raw = "\
total 48
drwxr-xr-x   5 alice staff   160 Nov 26 12:00 .
drwxr-xr-x  10 alice staff   320 Nov 26 12:00 ..
drwxr-xr-x  12 alice staff   384 Nov 26 12:00 src
-rw-r--r--   1 alice staff   412 Nov 26 12:00 Cargo.toml
-rw-r--r--   1 alice staff  5120 Nov 26 12:00 README.md
";
        let out = compact_ls_long(raw, false).unwrap();
        assert!(out.contains("dirs (1): src/"), "got: {out}");
        assert!(
            out.contains("files (2): Cargo.toml (412), README.md (5120)"),
            "got: {out}"
        );
        assert!(!out.contains("alice"), "should strip owner/perms: {out}");
        assert!(out.contains("pass --raw"), "got: {out}");
    }

    #[test]
    fn compacts_ls_long_without_dropping_human_readable_sizes() {
        let raw = "-rwxr-xr-x  1 alice staff  1.4M Nov 30 00:09 target/release/trm\n";
        let out = compact_ls_long(raw, false).unwrap();
        assert!(
            out.starts_with("files (1): target/release/trm (1.4M)\n"),
            "got: {out}"
        );
    }

    #[test]
    fn compacts_find_groups_by_dir() {
        let raw = "\
./src/main.rs
./src/cli.rs
./target/debug/trm
./.git/HEAD
./tests/integration.rs
";
        assert_eq!(
            compact_find_output(&raw.replace('\n', "\0"), false, false),
            "./.git/ HEAD\n./src/ main.rs, cli.rs\n./target/debug/ trm\n./tests/ integration.rs\n"
        );
    }
}
