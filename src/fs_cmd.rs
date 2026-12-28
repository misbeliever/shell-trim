use std::ffi::OsStr;
use std::io::IsTerminal;
use std::process::{Command, ExitCode};

use crate::cli::ExecTrimOptions;
use crate::wrap::{Mode, Tool};

const MAX_LS_ITEMS: usize = 80;
const MAX_FIND_ITEMS: usize = 80;
const DIRECT_FIND_PATHS: usize = 5;
const DIRECT_FIND_TOKENS: usize = 100;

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
/// The code of installed packages, for a search that starts inside `node_modules`.
const PACKAGE_DIRS: &[&str] = &["node_modules", "dist"];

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
    tool.run(Mode::Stdout, |output, _| {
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
    // Not `l`: without the type column a link reads like a file named `a -> b`
    let perms_ok = "-dps".contains(kind)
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

/// Folders and files with their sizes, or `None` if any line is not understood.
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

    (total_seen > 0).then(|| format_ls_groups(&dirs, &files, show_all))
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
    let Some((args, roots, tests)) = print0_args(&opts.args).filter(|_| !opts.raw) else {
        // Output of any other form may not be a list of paths. Only a trm flag that
        // reached find needs its stderr captured, for the hint
        if opts
            .args
            .iter()
            .any(|a| crate::cli::TRM_FLAGS.contains(&a.as_str()))
        {
            return tool.run(Mode::Stdout, |_, _| None);
        }
        return tool.passthrough();
    };
    tool.command = Command::new("find");
    tool.command.args(args);
    tool.run(Mode::Records, |output, _| {
        // Decoding would change a name that is not UTF-8: keep the native bytes
        let records = std::str::from_utf8(&output.stdout).ok()?;
        // Never replace the sole match with a shorter hidden-path notice.
        records.split_terminator('\0').nth(1)?;
        // A broad root must not bypass filtering just because another root is noisy.
        if !opts.all
            && crate::telemetry::estimate_tokens_for_lang(records.len(), "fs") <= DIRECT_FIND_TOKENS
            && records
                .split_terminator('\0')
                .nth(DIRECT_FIND_PATHS)
                .is_none()
            && roots
                .iter()
                .all(|root| is_noisy_path(root) && !root.split('/').any(|part| part == ".."))
        {
            return None;
        }
        let noise = Noise::new(roots, &tests);
        let compact = compact_find_output(records, &noise, opts.all);
        if compact.len() < output.stdout.len() || opts.all {
            Some(compact)
        } else {
            Some(filter_noisy_find_records(records, &noise))
        }
    })
}

/// One test or operator of a `find` expression, and its value if it takes one.
type Token<'a> = (&'a str, Option<&'a str>);

/// The same search with NUL-ended paths, so a newline in a name is not a separator.
/// `None` unless every argument is understood and the only output is the paths.
fn print0_args(args: &[String]) -> Option<(Vec<String>, &[String], Vec<Token<'_>>)> {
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
    let mut tokens = Vec::new();
    let mut i = start;
    while i < args.len() {
        let arg = args[i].as_str();
        tokens.push((arg, None));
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
        if values == 1 {
            tokens.pop();
            tokens.push((arg, Some(args[i + 1].as_str())));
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
    Some((out, &args[paths_start..start], tokens))
}

/// Which results of a search are build or git noise.
struct Noise<'a> {
    roots: Vec<Root<'a>>,
}

/// A starting path, and the noisy folders below it that results were asked to be in.
struct Root<'a> {
    path: &'a str,
    in_packages: bool,
    /// `-name` asks for the folder itself.
    by_name: Vec<&'static str>,
    /// `-path` and `-regex` ask for what is in the folder too.
    by_path: Vec<&'static str>,
}

impl<'a> Noise<'a> {
    /// Reads each pattern here, once: a search can have hundreds of patterns, and
    /// thousands of results to judge.
    fn new(roots: &'a [String], tests: &[Token]) -> Self {
        let spelled = |test: &str, pattern: &str| -> Vec<&'static str> {
            let dirs = NOISY_DIRS.iter().copied();
            dirs.filter(|dir| names_folder(test, pattern, dir))
                .collect()
        };
        let named: Vec<_> = named_tests(tests)
            .into_iter()
            .map(|(test, pattern)| (test, spelled(test, &pattern), pattern))
            .collect();
        let read_root = |path: &'a String| {
            let (mut by_name, mut by_path) = (Vec::new(), Vec::new());
            for (test, dirs, pattern) in &named {
                if matches!(*test, "-name" | "-iname") {
                    by_name.extend(dirs);
                } else if let Some(below) = path_below(pattern, path) {
                    // The starting path, repeated in the pattern, names nothing below it
                    by_path.extend(spelled(test, below));
                } else {
                    by_path.extend(dirs);
                }
            }
            // Many patterns can name the same few folders
            for dirs in [&mut by_name, &mut by_path] {
                dirs.sort_unstable();
                dirs.dedup();
            }
            Root {
                path,
                in_packages: is_in_packages(path),
                by_name,
                by_path,
            }
        };
        Noise {
            roots: roots.iter().map(read_root).collect(),
        }
    }

    /// Judges only what is below the starting path: its own folders were asked for. A
    /// path that several starting paths reach is hidden only if it is noise for each.
    fn hides(&self, path: &str) -> bool {
        is_noisy_path(path)
            && self
                .roots
                .iter()
                .filter_map(|root| Some((root, path_below(path, root.path)?)))
                .all(|(root, below)| {
                    let is_noise = |dir: &str| {
                        NOISY_DIRS.contains(&dir)
                            && !(root.in_packages && PACKAGE_DIRS.contains(&dir))
                    };
                    let name = below.rsplit('/').next().unwrap_or_default();
                    below.split('/').any(is_noise)
                        && !root.by_name.contains(&name)
                        && !below.split('/').any(|dir| root.by_path.contains(&dir))
                })
    }
}

/// The name and path tests that are not negated and not there to `-prune` a folder from
/// a search for something else, as in `-name target -prune -o -name '*.rs'`. A regular
/// expression is given as the path patterns it stands for.
fn named_tests<'a>(tokens: &[Token<'a>]) -> Vec<(&'a str, String)> {
    let mut named = Vec::new();
    let mut outer = Vec::new();
    let (mut group_negated, mut negate) = (false, false);
    for (i, &(token, value)) in tokens.iter().enumerate() {
        match token {
            "!" | "-not" => negate = !negate,
            "(" => {
                outer.push(group_negated);
                group_negated ^= std::mem::take(&mut negate);
            }
            ")" => group_negated = outer.pop().unwrap_or(false),
            "-a" | "-and" | "-o" | "-or" => {}
            _ => {
                let negated = group_negated ^ std::mem::take(&mut negate);
                if let Some(value) = value
                    && !negated
                    && matches!(
                        token.trim_start_matches("-i").trim_start_matches('-'),
                        "name" | "path" | "wholename" | "regex"
                    )
                    && !is_pruned_away(tokens, i)
                {
                    let test = match token {
                        "-regex" => "-path",
                        "-iregex" => "-ipath",
                        _ => {
                            named.push((token, value.to_string()));
                            continue;
                        }
                    };
                    let mut globs = regex_globs(value);
                    globs.retain(|glob| NOISY_DIRS.iter().any(|dir| names_folder(test, glob, dir)));
                    named.extend(globs.into_iter().map(|glob| (test, glob)));
                }
            }
        }
    }
    named
}

/// The `-o` branches of a group, or of the whole search, as far as they are read.
struct Branches {
    /// The finished ones all have a `-prune`.
    all_prune: bool,
    /// The current one has a `-prune`.
    prunes: bool,
    /// The current one has the test in question.
    has_test: bool,
}

/// Whether what passes the test at `index` is pruned and an `-o` branch without a
/// `-prune` lists something else. If every branch prunes, all the folders were asked for.
fn is_pruned_away(tokens: &[Token], index: usize) -> bool {
    let open = || Branches {
        all_prune: true,
        prunes: false,
        has_test: false,
    };
    let mut search = open();
    let mut groups: Vec<Branches> = Vec::new();
    let mut pruned = false;
    for (i, &(token, _)) in tokens.iter().enumerate() {
        if i == index {
            search.has_test = true;
            groups.iter_mut().for_each(|group| group.has_test = true);
        }
        let prunes = match token {
            "(" => {
                groups.push(open());
                false
            }
            // A group prunes if all its branches do
            ")" => groups.pop().is_some_and(|g| g.all_prune && g.prunes),
            _ => token == "-prune",
        };
        let current = groups.last_mut().unwrap_or(&mut search);
        if matches!(token, "-o" | "-or") {
            current.all_prune &= current.prunes;
            (current.prunes, current.has_test) = (false, false);
        } else if prunes {
            current.prunes = true;
            pruned |= current.has_test;
        }
    }
    pruned && !(search.all_prune && search.prunes)
}

/// Whether the pattern of a `find` test spells out this folder, as `*/target/*` and
/// `node_mod*` do, and does not just match it, as `*` and `d*` do.
fn names_folder(test: &str, pattern: &str, dir: &str) -> bool {
    let (pattern, dir) = if test.starts_with("-i") {
        (pattern.to_lowercase(), dir.to_lowercase())
    } else {
        (pattern.to_string(), dir.to_string())
    };
    let pattern = mark_wildcards(&pattern);
    if test.ends_with("name") && !test.ends_with("wholename") {
        return glob_spells(&pattern, &dir);
    }
    // A wildcard in a path pattern matches `/` too, so the folder can begin or end at one,
    // as in `*node_modules*package.json`
    pattern.split('/').any(|part| {
        let wild = || part.match_indices(WILD).map(|(at, _)| at);
        std::iter::once(0).chain(wild()).any(|from| {
            let ends = wild().map(|at| at + WILD.len_utf8());
            ends.chain([part.len()])
                .any(|to| from < to && glob_spells(&part[from..to], &dir))
        })
    })
}

/// More alternatives than this of a part of a regular expression are read as a wildcard.
const MAX_REGEX_GLOBS: usize = 256;

/// The path patterns a regular expression stands for, one for each choice it leaves:
/// `.*/\.(git|venv)/.*` is `*/.git/*` or `*/.venv/*`. Read loosely, because `find` has
/// several dialects: operators count with and without a backslash.
fn regex_globs(regex: &str) -> Vec<String> {
    let mut chars = regex.chars();
    let mut globs = regex_choices(&mut chars);
    while !chars.as_str().is_empty() {
        globs.append(&mut regex_choices(&mut chars));
    }
    globs
}

/// Reads up to the end of a group or of the expression.
fn regex_choices(chars: &mut std::str::Chars) -> Vec<String> {
    let wild = || vec!["*".to_string()];
    let nothing = || vec![String::new()];
    let mut done = Vec::new();
    let mut branch = nothing();
    // The last item, which a quantifier can still change
    let mut item = nothing();
    while let Some(mut c) = chars.next() {
        let escaped = c == '\\';
        if escaped {
            c = chars.next().unwrap_or(c);
        }
        let next = match c {
            ')' => break,
            '|' => {
                done.append(&mut join_choices(branch, &item));
                (branch, item) = (nothing(), nothing());
                continue;
            }
            '?' | '+' | '{' => {
                let optional = match c {
                    '{' => {
                        let count = chars.as_str();
                        chars.by_ref().find(|c| *c == '}');
                        count.starts_with(['0', ','])
                    }
                    _ => c == '?',
                };
                item = repeat_choices(&item, optional, c != '?');
                continue;
            }
            '*' if !escaped => {
                item = repeat_choices(&item, true, true);
                continue;
            }
            '(' => regex_choices(chars),
            '[' if !escaped => regex_class(chars),
            // A lone dot mostly stands for itself, as in `.*/.git/.*`
            '.' if !escaped
                && ["*", "+", "?", "{", "\\+", "\\?", "\\{"]
                    .iter()
                    .any(|repeat| chars.as_str().starts_with(repeat)) =>
            {
                wild()
            }
            '^' | '$' if !escaped => nothing(),
            'b' | 'B' | '<' | '>' | '`' | '\'' if escaped => nothing(),
            'w' | 'W' | 's' | 'S' | 'd' | 'D' | '1'..='9' if escaped => wild(),
            _ => vec![glob_char(c)],
        };
        branch = join_choices(branch, &item);
        item = next;
    }
    done.append(&mut join_choices(branch, &item));
    done
}

fn join_choices(branch: Vec<String>, item: &[String]) -> Vec<String> {
    if branch.len() * item.len() > MAX_REGEX_GLOBS {
        return branch.into_iter().map(|glob| glob + "*").collect();
    }
    branch
        .iter()
        .flat_map(|glob| item.iter().map(move |end| format!("{glob}{end}")))
        .collect()
}

fn repeat_choices(item: &[String], optional: bool, repeats: bool) -> Vec<String> {
    if item == ["*"] {
        return item.to_vec();
    }
    let more = if repeats { "*" } else { "" };
    let mut choices: Vec<String> = item.iter().map(|glob| format!("{glob}{more}")).collect();
    if optional {
        choices.push(String::new());
    }
    choices
}

/// The characters of a class, whose `[` is read already. A range, a named class or a
/// negated one is a wildcard.
fn regex_class(chars: &mut std::str::Chars) -> Vec<String> {
    let mut class = String::new();
    while let Some(c) = chars.next() {
        if c == ']' && !matches!(class.as_str(), "" | "^") {
            break;
        }
        class.push(c);
        if c == '[' && chars.as_str().starts_with([':', '.', '=']) {
            class.extend(chars.by_ref().take_while(|c| *c != ']'));
        }
    }
    if class.starts_with('^') || class.contains('[') || class.trim_matches('-').contains('-') {
        return vec!["*".to_string()];
    }
    class.chars().map(glob_char).collect()
}

/// A glob that matches just this character.
fn glob_char(c: char) -> String {
    if "*?[\\".contains(c) {
        format!("\\{c}")
    } else {
        c.to_string()
    }
}

/// Stands for any wildcard of a glob.
const WILD: char = '\0';

/// A glob with its escapes resolved and each wildcard replaced by `WILD`.
fn mark_wildcards(glob: &str) -> String {
    let mut pattern = String::new();
    let mut chars = glob.chars();
    while let Some(c) = chars.next() {
        match c {
            '*' | '?' => pattern.push(WILD),
            '[' if chars.as_str().contains(']') => {
                chars.by_ref().find(|c| *c == ']');
                pattern.push(WILD);
            }
            '\\' => pattern.extend(chars.next()),
            _ => pattern.push(c),
        }
    }
    pattern
}

/// Whether a marked glob matches `name` with three or more characters written out.
fn glob_spells(pattern: &str, name: &str) -> bool {
    if pattern.chars().filter(|c| *c != WILD).count() < 3 {
        return false;
    }
    let mut parts = pattern.split(WILD);
    let Some(mut rest) = parts.next().and_then(|first| name.strip_prefix(first)) else {
        return false;
    };
    let Some(last) = parts.next_back() else {
        return rest.is_empty();
    };
    for part in parts {
        let Some(at) = rest.find(part) else {
            return false;
        };
        rest = &rest[at + part.len()..];
    }
    rest.ends_with(last)
}

/// The rest of a path `find` printed for this starting path, which it repeats as typed
/// except for slashes at the end.
fn path_below<'a>(path: &'a str, root: &str) -> Option<&'a str> {
    let rest = path.strip_prefix(root.trim_end_matches('/'))?;
    (rest.is_empty() || rest.starts_with('/')).then_some(rest)
}

fn is_in_packages(root: &str) -> bool {
    let mut dirs: Vec<&str> = Vec::new();
    for dir in root.split('/') {
        match dir {
            "" | "." => {}
            ".." => drop(dirs.pop()),
            _ => dirs.push(dir),
        }
    }
    dirs.contains(&"node_modules")
}

fn compact_find_output(raw: &str, noise: &Noise, show_all: bool) -> String {
    // Folder, name and number of build folders on the path
    let mut kept: Vec<(String, String, usize)> = Vec::new();
    let mut skipped_noisy = 0usize;

    for line in raw.split_terminator('\0') {
        if line.is_empty() {
            continue;
        }
        if !show_all && noise.hides(line) {
            skipped_noisy += 1;
            continue;
        }
        // Split the text itself: a path library would drop `/.` and trailing slashes
        let (dir, name) = match line.rsplit_once('/') {
            Some((dir, name)) if !name.is_empty() => (dir, name),
            _ => (".", line),
        };
        let build_dirs = line.split('/').filter(|d| NOISY_DIRS.contains(d)).count();
        kept.push((quote_name(dir), quote_name(name), build_dirs));
    }

    if kept.is_empty() && skipped_noisy == 0 {
        return raw.to_string();
    }

    let cap = if show_all { usize::MAX } else { MAX_FIND_ITEMS };
    kept.sort_by(|a, b| a.0.cmp(&b.0));
    // Build output that was asked for must not push the project's own files over the cap
    let mut by_priority: Vec<usize> = (0..kept.len()).collect();
    by_priority.sort_by_key(|&i| kept[i].2);
    let mut shown = vec![false; kept.len()];
    for i in by_priority.into_iter().take(cap) {
        shown[i] = true;
    }

    let mut out = String::new();
    let mut hidden_files = 0usize;
    let mut hidden_dirs = 0usize;
    let mut shown = shown.into_iter();

    for group in kept.chunk_by(|a, b| a.0 == b.0) {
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

    if hidden_files > 0 || skipped_noisy > 0 {
        let mut notes = Vec::new();
        if hidden_files > 0 {
            notes.push(format!("+{hidden_files} more in {hidden_dirs} dirs"));
        }
        if skipped_noisy > 0 {
            notes.push(noisy_note(skipped_noisy));
        }
        out.push_str(&find_notice(&notes.join(", ")));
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

fn noisy_note(count: usize) -> String {
    format!("{count} noisy build/git paths hidden")
}

fn find_notice(omitted: &str) -> String {
    format!("[trm: {omitted} — pass --all to show all paths]\n")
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

fn filter_noisy_find_records(raw: &str, noise: &Noise) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut hidden = 0usize;
    for line in raw.split_terminator('\0') {
        if noise.hides(line) {
            hidden += 1;
        } else {
            out.push_str(&quote_name(line));
            out.push('\n');
        }
    }
    if hidden > 0 {
        out.push_str(&find_notice(&noisy_note(hidden)));
    }
    out
}

pub(crate) fn is_noisy_path(path: &str) -> bool {
    path.split('/').any(|seg| NOISY_DIRS.contains(&seg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compacts_ls_long_and_strips_metadata_noise() {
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
    }

    #[test]
    fn compacts_ls_long_without_dropping_human_readable_sizes() {
        let raw = "-rwxr-xr-x  1 alice staff  1.4M Nov 30 00:09 target/release/trm\n";
        assert_eq!(
            compact_ls_long(raw, false).unwrap().trim_end(),
            "files (1): target/release/trm (1.4M)"
        );
    }

    #[test]
    fn compacts_find_groups_by_dir_and_hides_noisy_paths() {
        let raw = "\
./src/main.rs
./src/cli.rs
./target/debug/trm
./.git/HEAD
./tests/integration.rs
";
        let roots = [".".to_string()];
        let noise = Noise::new(&roots, &[]);
        let out = compact_find_output(&raw.replace('\n', "\0"), &noise, false);
        assert!(out.contains("./src/ main.rs, cli.rs"), "got: {out}");
        assert!(out.contains("./tests/ integration.rs"), "got: {out}");
        assert!(!out.contains(".git/HEAD"), "should hide .git: {out}");
        assert!(!out.contains("target/debug"), "should hide target: {out}");
        assert!(out.contains("2 noisy build/git paths hidden"), "got: {out}");
    }
}
