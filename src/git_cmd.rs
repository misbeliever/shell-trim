use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};

use crate::cli::ExecTrimOptions;
use crate::wrap::{Mode, Tool};

const MAX_DIFF_LINES_PER_FILE: usize = 120;
const LOG_NOTICE: &str = "[trm: one line per commit, newest 20 at most, no author, date, \
    message body or notes — `trm git log -20` for those, `trm git --raw log` for all]\n";

const LOCKFILES: &[&str] = &[
    "Cargo.lock",
    "package-lock.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "Podfile.lock",
    "Package.resolved",
    "Gemfile.lock",
    "poetry.lock",
    "uv.lock",
    "composer.lock",
];

pub(crate) fn chdir_prefix_len(args: &[String]) -> usize {
    args.as_chunks::<2>()
        .0
        .iter()
        .take_while(|pair| pair[0] == "-C")
        .count()
        * 2
}

/// Whether `trm git` shortens the output of git with these arguments (without the
/// `--raw` and `--all` it was given), as opposed to running git as it is. The hook asks
/// this before it adds `trm`.
pub(crate) fn shortens(args: &[String]) -> bool {
    let skip = chdir_prefix_len(args);
    let rest = args.get(skip + 1..).unwrap_or(&[]);
    match args.get(skip).map(String::as_str) {
        // Any argument says what the caller wants to see
        Some("status") => rest.is_empty(),
        // The short log is a command of its own, which leaves out `-C`
        Some("log") => args.len() == 1,
        Some("diff") => !is_diff_check(rest) && !is_already_compact_diff(rest),
        Some("show") => !is_already_compact_show(rest),
        _ => false,
    }
}

pub fn run(opts: &ExecTrimOptions) -> Result<ExitCode, String> {
    let subcmd = opts
        .args
        .get(chdir_prefix_len(&opts.args))
        .map(|s| s.as_str())
        .unwrap_or("");
    let shorten = !opts.raw && shortens(&opts.args);

    if shorten && !opts.all && subcmd == "log" {
        return run_compact_log(opts);
    }

    let mut command = Command::new("git");
    let chdir = &opts.args[..chdir_prefix_len(&opts.args)];
    if shorten && !opts.all && subcmd == "status" && !untracked_files_are_set(chdir) {
        // Git leaves out its hints on what to type next, and prints everything else
        command.args(["-c", "advice.statusHints=false"]);
    }
    command.stdin(Stdio::inherit()).args(&opts.args);
    let verb = if crate::cli::git_subcommand(&opts.args) == Some("log") {
        Some("log")
    } else {
        opts.args
            .get(chdir_prefix_len(&opts.args))
            .map(String::as_str)
    };
    let event = verb
        .filter(|verb| matches!(*verb, "diff" | "status" | "log" | "show"))
        .map(|verb| ("git", format!("git:{verb}"), "git"));
    // Only a diff or a show is left to shorten. Anything else is git itself, on the
    // caller's terminal: color, decoration, pager and prompts
    if !(shorten && matches!(subcmd, "diff" | "show")) {
        return git_tool(command, opts, event).passthrough();
    }
    git_tool(command, opts, event).run(Mode::Stdout, |output| {
        // 1 says that there are differences. After an error the output is not whole
        if output.status.code().is_none_or(|code| code > 1) {
            return None;
        }
        // Decoding would change a line that is not UTF-8
        let raw = std::str::from_utf8(&output.stdout).ok()?;
        let has_diff = || raw.starts_with("diff --git ") || raw.contains("\ndiff --git ");
        let known = subcmd == "diff" || has_diff() && only_diffs_look_like_diffs(&opts.args);
        known.then(|| trim_git_diff(raw, (!opts.all).then_some(&opts.args)))
    })
}

fn git_tool<'a>(
    command: Command,
    opts: &'a ExecTrimOptions,
    event: Option<(&'a str, String, &'a str)>,
) -> Tool<'a> {
    Tool {
        program: "git",
        command,
        opts,
        event,
    }
}

/// The arguments before `--`: after it they are paths, whatever they look like.
fn options(args: &[String]) -> impl Iterator<Item = &String> {
    args.iter().take_while(|a| *a != "--")
}

/// Checks and exit-status queries that do not request a patch or diff summary.
pub(crate) fn is_diff_check(args: &[String]) -> bool {
    let (mut quiet, mut check, mut exit_code, mut no_output) = (false, false, false, false);
    for arg in options(args) {
        match arg.as_str() {
            "--quiet" => quiet = true,
            "--no-quiet" => quiet = false,
            "--check" => check = true,
            "--exit-code" => exit_code = true,
            "--no-exit-code" => exit_code = false,
            "-s" | "--no-patch" => no_output = true,
            "-p" | "-u" | "--patch" | "--unified" | "--patch-with-raw" | "--patch-with-stat"
            | "--binary" | "--raw" | "--stat" | "--numstat" | "--shortstat" | "--summary"
            | "--compact-summary" | "--dirstat" | "--cumulative" | "--dirstat-by-file" => {
                no_output = false;
            }
            arg if arg.starts_with("-U")
                || arg.starts_with("--unified=")
                || arg.starts_with("--stat=")
                || arg.starts_with("--stat-width=")
                || arg.starts_with("--stat-count=")
                || arg.starts_with("--stat-name-width=")
                || arg.starts_with("--stat-graph-width=")
                || arg.starts_with("--dirstat=")
                || arg.starts_with("--dirstat-by-file=") =>
            {
                no_output = false;
            }
            _ => {}
        }
    }
    quiet || check || (exit_code && no_output)
}

/// Summaries, binary patches, diffs whose lines do not start with what was done to them, as in
/// color, and options that change only the header lines a trimmed diff leaves out.
fn is_already_compact_diff(args: &[String]) -> bool {
    options(args).any(|a| {
        matches!(
            a.as_str(),
            "--stat" | "--shortstat" | "--numstat" | "--name-only" | "--name-status"
        ) || a.starts_with("--word-diff")
            || a.starts_with("--color-words")
            || a.starts_with("--output-indicator")
            || a.starts_with("--abbrev=")
            || matches!(
                a.as_str(),
                "--color"
                    | "--color=always"
                    | "--binary"
                    | "--abbrev"
                    | "--full-index"
                    | "--combined-all-paths"
            )
    })
}

fn is_already_compact_show(args: &[String]) -> bool {
    is_already_compact_diff(args)
        || options(args).any(|a| {
            a == "-s"
                || a == "--no-patch"
                || a == "--oneline"
                // Names that can be read once, and may be those of any object
                || a == "--stdin"
                || a.starts_with("--format")
                || a.starts_with("--pretty")
                || (!a.starts_with('-') && a.contains(':'))
        })
}

/// Whether Git's settings say which untracked files a status lists. If they say none, only
/// a hint tells that there may be some.
fn untracked_files_are_set(chdir: &[String]) -> bool {
    Command::new("git")
        .args(chdir)
        .args(["config", "--get", "status.showUntrackedFiles"])
        .output()
        .is_ok_and(|out| out.status.success())
}

fn run_compact_log(opts: &ExecTrimOptions) -> Result<ExitCode, String> {
    let mut command = Command::new("git");
    // A signature check would add lines of its own
    command.args(["log", "--oneline", "--no-show-signature", "-n", "20"]);
    let mut printed = (0, 0);
    let exit = git_tool(command, opts, None).run(Mode::Stdout, |output| {
        let lines = output.stdout.iter().filter(|&&b| b == b'\n').count();
        printed = (lines, output.stdout.len());
        None
    })?;
    let (lines, bytes) = printed;
    if bytes > 0 {
        crate::output::write(LOG_NOTICE.as_bytes())?;
        // The full log is never produced, so no savings are claimed
        let event = Some(("git", "git:log".to_string(), "git"));
        git_tool(Command::new("git"), opts, event).log("auto", "trimmed", lines, bytes, bytes);
    }
    Ok(exit)
}

fn is_skipped_file(path: &str) -> bool {
    // Git puts quotes around a name with letters it escapes
    let path = path
        .strip_prefix('"')
        .and_then(|path| path.strip_suffix('"'))
        .unwrap_or(path);
    let name = std::path::Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path);
    LOCKFILES.contains(&name)
        || [".min.js", ".min.css", ".pb.go"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
}

/// A file left out of the diff, counted while its lines go by.
struct Skipped {
    /// Where its one-line stand-in goes, once the counts are known
    at: usize,
    added: usize,
    removed: usize,
    binary: bool,
    /// Whether a line was left out that says more than the stand-in
    hidden: bool,
}

impl Skipped {
    fn at(at: usize) -> Self {
        Self {
            at,
            added: 0,
            removed: 0,
            binary: false,
            hidden: false,
        }
    }

    fn finish(self, out: &mut [String], cut: &mut Vec<(String, bool)>, file: &str) {
        if !self.hidden {
            // Only its mode or its name changed, and that is shown
            out[self.at] = format!("=== {file} ===");
            cut.pop();
            return;
        }
        let size = if self.binary {
            "binary changed".to_string()
        } else {
            format!("+{}/-{}", self.added, self.removed)
        };
        out[self.at] = format!("=== {file} (skipped, {size} — lockfile/minified/generated) ===");
    }
}

/// The file of a `diff --git` line whose two halves name the same one: without prefixes, with
/// others than `a/` and `b/`, or quoted.
fn name_given_twice(names: &str) -> Option<String> {
    let (old, new) = names.split_at_checked(names.len() / 2)?;
    let new = new.strip_prefix(' ')?;
    if old == new {
        return Some(new.to_string());
    }
    let parts = |name: &str| -> Option<(bool, String)> {
        let quoted = name.starts_with('"');
        let name = name.strip_prefix('"').unwrap_or(name);
        // One letter and a slash
        let rest = name.get(1..)?.strip_prefix('/')?;
        Some((quoted, rest.to_string()))
    };
    let (old, new) = (parts(old)?, parts(new)?);
    let quote = if new.0 { "\"" } else { "" };
    (old == new).then(|| format!("{quote}{}", new.1))
}

/// Lines that say a file was created, removed, moved, changed mode or merged with a conflict.
const MODE_LINES: [&str; 9] = [
    "old mode ",
    "new mode ",
    "new file mode ",
    "deleted file mode ",
    "rename from ",
    "rename to ",
    "copy from ",
    "copy to ",
    "remerge ",
];

/// The other lines between the `diff` line of a file and its first hunk.
const HEADER_LINES: [&str; 7] = [
    "index ",
    // In the combined diff of a merge
    "mode ",
    "similarity index ",
    "dissimilarity index ",
    "Binary files ",
    "--- ",
    "+++ ",
];

/// Whether a line between hunks is still part of the file's diff. `names`: those of its
/// `diff` line, until the first hunk.
fn is_file_line(line: &str, names: Option<&str>) -> bool {
    let starts = |prefixes: &[&str]| prefixes.iter().any(|p| line.starts_with(p));
    if starts(&["diff --git ", "@@ ", "\\"]) {
        return true;
    }
    let Some(names) = names else {
        return false;
    };
    // What an external diff program prints about the next file has no `diff` line, only its
    // name. Git ends a name that has a space with a tab
    let name = |prefix| {
        let name = line.strip_prefix(prefix)?;
        Some(name.strip_suffix('\t').unwrap_or(name))
    };
    if let Some(old) = name("--- ") {
        let rest = names.strip_prefix(old);
        return old == "/dev/null" || rest.is_some_and(|rest| rest.starts_with(' '));
    }
    if let Some(new) = name("+++ ") {
        let rest = names.strip_suffix(new);
        return new == "/dev/null" || rest.is_some_and(|rest| rest.ends_with(' '));
    }
    starts(&MODE_LINES) || starts(&HEADER_LINES)
}

/// Whether nothing `git show` prints around its diffs could be taken for a line of one. The
/// text of a tag, a file shown by its hash and a message in some formats are not indented.
/// Without the diffs, that text is all git prints.
fn only_diffs_look_like_diffs(args: &[String]) -> bool {
    let first = chdir_prefix_len(args) + 1;
    // Git takes no option after a path
    let is_path = |a: &String| !a.starts_with('-') && names_a_file(args, a);
    let options = options(&args[first..]).take_while(|a| !is_path(a) && *a != "--end-of-options");
    let (before, after) = args.split_at(first + options.count());
    let looks_like_a_diff = |line: &[u8]| {
        let starts = |prefixes: &[&str]| prefixes.iter().any(|p| line.starts_with(p.as_bytes()));
        starts(&["diff --", "@@", "\\", "Submodule "])
            || starts(&MODE_LINES)
            || starts(&HEADER_LINES)
    };
    Command::new("git")
        .args(before)
        .arg("-s")
        .args(after)
        .output()
        .is_ok_and(|out| {
            out.status.success() && !out.stdout.split(|&b| b == b'\n').any(looks_like_a_diff)
        })
}

/// Whether a file has the name `argument` in the folder git runs in.
fn names_a_file(args: &[String], argument: &str) -> bool {
    args[..chdir_prefix_len(args)]
        .chunks(2)
        .fold(PathBuf::new(), |folder, pair| folder.join(&pair[1]))
        .join(argument)
        .symlink_metadata()
        .is_ok()
}

/// The path of a `Submodule` line: `Submodule path 1a2b..3c4d (rewind):`, or without commits
/// when only its files changed.
fn submodule_path(rest: &str) -> &str {
    [" contains untracked content", " contains modified content"]
        .iter()
        .find_map(|state| rest.strip_suffix(state))
        .or_else(|| {
            let (path, _) = rest.rsplit_once("..")?;
            Some(path.rsplit_once(' ')?.0)
        })
        .unwrap_or("")
}

/// The old and new lines that follow a `@@ -1,2 +3 @@` header.
fn hunk_size(line: &str) -> Option<(usize, usize)> {
    let mut ranges = line.strip_prefix("@@ -")?.split(' ');
    let count = |range: &str| match range.split_once(',') {
        Some((_, count)) => count.parse().ok(),
        None => Some(1),
    };
    let old = count(ranges.next()?)?;
    let new = count(ranges.next()?.strip_prefix('+')?)?;
    Some((old, new))
}

/// The notice that says how to print a cut diff in full. The command typed may have been
/// plain `git`, which the hook changed, so options of trm alone would mean nothing to its
/// reader. `cut`: the files that miss lines, and whether git knows each by that name from
/// its root.
fn cut_notice(args: &[String], cut: &[(String, bool)]) -> String {
    let skip = chdir_prefix_len(args);
    // What was read from there is gone
    let read_once = |a: &String| {
        let file = a.strip_prefix("-O").unwrap_or(a);
        matches!(file, "-" | "--stdin")
            || file != "/dev/null"
                && ["/dev/", "/proc/", "/tmp/zsh"]
                    .iter()
                    .any(|p| file.starts_with(p))
    };
    if args.iter().any(read_once) {
        return "[trm: diff cut — to see all of it, run the same line again with git written as \
                `trm git --all`]"
            .to_string();
    }
    // Git on macOS may spell an accented letter otherwise than the repository does
    let known = cut.iter().all(|(file, known)| *known && file.is_ascii());
    if !known || !can_name_a_file(args) {
        return format!("[trm: diff cut — full: `trm git --all{}`]", quoted(args));
    }
    // From the root of the repository, whatever folder this runs in. The short form `:/`
    // reads more signs after it, such as the `_` of `__init__.py`
    let command = |file: &str| {
        let file = quote_argument(&format!(":(top,literal){file}"));
        let args = quoted(&args[..skip + options(&args[skip..]).count()]);
        format!("`trm git --all{args} -- {file}`")
    };
    match cut {
        [(file, _)] => format!("[trm: diff cut — full: {}]", command(file)),
        // Rarely is every file needed, and least of all a lockfile
        _ => {
            let (file, _) = cut
                .iter()
                .find(|(file, _)| !is_skipped_file(file))
                .unwrap_or(&cut[0]);
            format!(
                "[trm: diff cut in {} files — one in full, others by their name: {}]",
                cut.len(),
                command(file)
            )
        }
    }
}

/// Whether the same command limited to one file prints the same diff of that file. Git
/// applies some options after that limit, so only those known not to matter are allowed.
fn can_name_a_file(args: &[String]) -> bool {
    let skip = chdir_prefix_len(args);
    let is_show = args[skip] == "show";
    let separated = args.iter().any(|a| a == "--");
    let harmless = |a: &String| {
        if a.starts_with('-') {
            return matches!(
                a.as_str(),
                "--cached"
                    | "--staged"
                    | "--merge-base"
                    | "-p"
                    | "-u"
                    | "--patch"
                    | "-w"
                    | "-b"
                    | "--ignore-all-space"
                    | "--ignore-space-change"
                    | "--ignore-blank-lines"
                    | "--function-context"
                    | "-W"
                    | "--no-color"
                    | "--no-ext-diff"
                    | "--no-renames"
                    | "--minimal"
                    | "--patience"
                    | "--histogram"
            ) || ["-U", "--unified="].iter().any(|p| {
                a.strip_prefix(p)
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            });
        }
        // Commits git walks to are chosen by the file. `HEAD:x` is a file itself, and
        // without `--` other files may be named
        let walks = is_show && (a.contains("..") || a.trim_end_matches('^').contains('^'));
        !walks && !a.contains(['*', '?', '[', ':']) && (separated || !names_a_file(args, a))
    };
    // With this setting, names are not from the root
    let relative = || {
        let mut query: Vec<&str> = args[..skip].iter().map(String::as_str).collect();
        query.extend(["config", "--type=bool", "--get", "diff.relative"]);
        Command::new("git")
            .args(query)
            .output()
            .is_ok_and(|out| out.stdout.trim_ascii() == b"true")
    };
    std::env::var_os("GIT_LITERAL_PATHSPECS").is_none()
        && options(&args[skip + 1..]).all(harmless)
        && !relative()
}

/// The arguments as a shell takes them, each after a space.
fn quoted(args: &[String]) -> String {
    args.iter()
        .map(|a| format!(" {}", quote_argument(a)))
        .collect()
}

/// An argument as a shell takes it, in quotes only where it needs them.
pub(crate) fn quote_argument(argument: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_-./:=@%+,~".contains(c);
    // A shell may expand a `~` after `=` or `:` too
    let expands =
        argument.starts_with(['~', '=']) || ["=~", ":~"].iter().any(|t| argument.contains(t));
    if !argument.is_empty() && !expands && argument.chars().all(plain) {
        return argument.to_string();
    }
    format!("'{}'", argument.replace('\'', "'\\''"))
}

/// `args`: those git was given, to name the command that shows a file whose lines are cut.
/// Without them nothing is cut.
pub fn trim_git_diff(raw: &str, args: Option<&[String]>) -> String {
    let show_all = args.is_none();
    let mut out = Vec::new();
    let mut cur_file = String::new();
    // Whether both sides have the name `cur_file`
    let mut same_name = false;
    let mut in_submodule = false;
    let mut submodules: Vec<&str> = Vec::new();
    let mut cut: Vec<(String, bool)> = Vec::new();
    let mut skipping: Option<Skipped> = None;
    // Between a file's `diff` line and its first hunk: the two names of that line
    let mut headers: Option<String> = None;
    let mut name_line = 0;
    // The old and new lines the current hunk has yet to give. They end where its header
    // says, so what follows is known in any `format.pretty` of a `git show`
    let mut hunk = (0usize, 0usize);
    // The line cap is per file: what `git show` prints about a commit is outside it
    let mut in_file = false;
    let mut file_lines_shown = 0usize;
    let mut file_lines_omitted = 0usize;

    let flush_omitted = |out: &mut Vec<String>, file: &str, omitted: &mut usize| {
        if *omitted > 0 {
            out.push(format!("… (+{} more diff lines in {file})", *omitted));
            *omitted = 0;
        }
    };

    // Only the newline is git's: a carriage return belongs to the file's line
    for line in raw.split_terminator('\n') {
        let in_body = hunk != (0, 0);
        let (mut added, mut removed) = (false, false);
        if in_body {
            match line.bytes().next() {
                Some(b'+') => {
                    hunk.1 = hunk.1.saturating_sub(1);
                    added = true;
                }
                Some(b'-') => {
                    hunk.0 = hunk.0.saturating_sub(1);
                    removed = true;
                }
                // "\ No newline at end of file"
                Some(b'\\') => {}
                _ => hunk = (hunk.0.saturating_sub(1), hunk.1.saturating_sub(1)),
            }
        } else if (in_file || headers.is_some()) && !is_file_line(line, headers.as_deref()) {
            if let Some(skipped) = skipping.take() {
                skipped.finish(&mut out, &mut cut, &cur_file);
            }
            flush_omitted(&mut out, &cur_file, &mut file_lines_omitted);
            in_file = false;
            headers = None;
        }

        if let Some(rest) = line.strip_prefix("diff --git ") {
            if let Some(skipped) = skipping.take() {
                skipped.finish(&mut out, &mut cut, &cur_file);
            }
            flush_omitted(&mut out, &cur_file, &mut file_lines_omitted);
            in_submodule = submodules
                .iter()
                .any(|path| rest.contains(&format!("{path}/")));
            // `a/path b/path`. A path can hold ` b/` itself
            let half = rest.len().saturating_sub("a/ b/".len()) / 2;
            let twice = rest
                .strip_prefix("a/")
                .and_then(|names| names.get(..half))
                .filter(|name| rest == format!("a/{name} b/{name}"));
            same_name = twice.is_some() && !in_submodule;
            cur_file = twice
                .map(str::to_string)
                .or_else(|| name_given_twice(rest))
                .or_else(|| rest.rsplit_once(" b/").map(|(_, b)| b.to_string()))
                .unwrap_or_else(|| rest.to_string());
            file_lines_shown = 0;
            headers = Some(rest.to_string());
            in_file = true;
            if !show_all && is_skipped_file(&cur_file) {
                cut.push((cur_file.clone(), same_name));
                skipping = Some(Skipped::at(out.len()));
                out.push(String::new());
            } else {
                name_line = out.len();
                out.push(format!("=== {cur_file} ==="));
            }
            continue;
        }

        // A merge's combined diff has headers of its own
        let combined = ["diff --cc ", "diff --combined "]
            .iter()
            .find_map(|p| line.strip_prefix(p));
        if let Some(name) = combined.filter(|_| !in_body) {
            headers = Some(format!("a/{name} b/{name}"));
            same_name = true;
        }
        let was_header = headers.is_some();
        if in_file && !in_body && line.starts_with("@@") {
            headers = None;
            hunk = hunk_size(line).unwrap_or_default();
        } else if !in_body && line.starts_with("Binary files ") {
            headers = None;
        }

        if !in_body {
            // With `--no-prefix` the two names are not `a/` and `b/` of one file, and a file
            // of a submodule has no path in this repository
            let moved = headers.is_some()
                && ["rename from ", "copy from "]
                    .iter()
                    .any(|p| line.starts_with(p));
            if moved {
                same_name = false;
                if skipping.is_some()
                    && let Some(last) = cut.last_mut()
                {
                    last.1 = false;
                }
            }
            // The `diff` line does not tell where one name ends and the next begins
            let new_name = ["rename to ", "copy to "]
                .iter()
                .find_map(|p| line.strip_prefix(p))
                // Those of a submodule are given from its own folder
                .filter(|_| headers.is_some() && in_file && !in_submodule);
            if let Some(name) = new_name {
                cur_file = name.to_string();
                if skipping.is_some() {
                    if let Some(last) = cut.last_mut() {
                        last.0.clone_from(&cur_file);
                    }
                } else if !show_all && is_skipped_file(&cur_file) {
                    cut.push((cur_file.clone(), false));
                    skipping = Some(Skipped::at(name_line));
                } else {
                    out[name_line] = format!("=== {cur_file} ===");
                }
            }
            submodules.extend(line.strip_prefix("Submodule ").map(submodule_path));
        }

        if let Some(skipped) = &mut skipping {
            // A skipped file still shows what happened to the file itself
            let is = |prefixes: &[&str]| prefixes.iter().any(|p| line.starts_with(p));
            let binary = !in_body && line.starts_with("Binary files ");
            if !in_body && is(&MODE_LINES) {
                out.push(line.to_string());
            } else {
                skipped.hidden |= in_body || binary || !is(&HEADER_LINES);
            }
            skipped.added += usize::from(added);
            skipped.removed += usize::from(removed);
            skipped.binary |= binary;
            continue;
        }

        // Drop noisy file headers. Anywhere else the same text is content. Only the `index`
        // line tells a link, and only `---` the old name of a file compared with another
        if was_header
            && (line.starts_with("index ") && !line.ends_with(" 120000")
                || line.starts_with("--- a/") && same_name
                || line.starts_with("+++ b/"))
        {
            continue;
        }

        if !show_all && in_file && file_lines_shown >= MAX_DIFF_LINES_PER_FILE {
            if file_lines_omitted == 0 {
                cut.push((cur_file.clone(), same_name));
            }
            file_lines_omitted += 1;
            continue;
        }

        out.push(line.to_string());
        file_lines_shown += 1;
    }

    if let Some(skipped) = skipping {
        skipped.finish(&mut out, &mut cut, &cur_file);
    }
    flush_omitted(&mut out, &cur_file, &mut file_lines_omitted);

    if out.is_empty() {
        return raw.to_string();
    }
    if let Some(args) = args.filter(|_| !cut.is_empty()) {
        cut.sort_unstable();
        cut.dedup();
        out.push(cut_notice(args, &cut));
    }
    let mut s = out.join("\n");
    s.push('\n');
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_follows_a_skipped_or_cut_file_stays() {
        let size = MAX_DIFF_LINES_PER_FILE + 5;
        let long = "+x\n".repeat(size);
        let message = "    why\n".repeat(MAX_DIFF_LINES_PER_FILE + 5);
        for file in ["a.pb.go", "a.rs"] {
            let raw = format!(
                "commit 1\n{message}diff --git a/{file} b/{file}\nrename from old\nrename to {file}\n@@ -0,0 +1,{size} @@\n{long}\ncommit 2\n{message}    last\n"
            );
            let trimmed = trim_git_diff(&raw, Some(&["show".to_string()]));
            let (_, second) = trimmed.split_once("commit 2\n").expect(&trimmed);
            let kept = second
                .strip_prefix(&format!("{message}    last\n"))
                .expect(second);
            assert!(
                kept.starts_with("[trm: diff cut") && kept.lines().count() == 1,
                "{kept}"
            );
            assert!(
                trimmed.starts_with(&format!("commit 1\n{message}===")),
                "{file}"
            );
            assert!(trimmed.contains("rename from old"), "{file}: {trimmed}");
        }
    }

    #[test]
    fn a_moved_file_goes_by_its_whole_new_name() {
        let args = ["diff".to_string()];
        let moved = |from: &str, to: &str, how: &str| {
            let raw = format!(
                "diff --git a/{from} b/{to}\nsimilarity index 90%\n{how} from {from}\n{how} to {to}\nindex 1..2 100644\n--- a/{from}\n+++ b/{to}\n@@ -1 +1 @@\n-rename to x\n+copy to y\n"
            );
            trim_git_diff(&raw, Some(&args))
        };
        for how in ["rename", "copy"] {
            let trimmed = moved("old.txt", "dir b/y.txt", how);
            assert!(trimmed.starts_with("=== dir b/y.txt ===\n"), "{trimmed}");
            assert_eq!(trimmed.matches("===").count(), 2, "{trimmed}");
            let skipped = moved("old", "dir b/Cargo.lock", how);
            assert!(
                skipped.contains("=== dir b/Cargo.lock (skipped, +1/-1 "),
                "{skipped}"
            );
        }
        // Without prefixes, two folders look like the `a/` and `b/` of one file
        let raw = "diff --git a/x b/x\nrename from a/x\nrename to b/x\n";
        assert!(trim_git_diff(raw, Some(&args)).starts_with("=== b/x ===\n"));
    }

    #[test]
    fn a_file_goes_by_its_whole_name_whatever_comes_before_it() {
        let args = ["diff".to_string()];
        for (names, name) in [
            ("a/k b/x b/k b/x", "k b/x"),
            ("k b/x k b/x", "k b/x"),
            ("b/x b/x", "b/x"),
            ("b/k b/x a/k b/x", "k b/x"),
            ("i/x w/x", "x"),
            (r#""a/\303\274 b/x" "b/\303\274 b/x""#, r#""\303\274 b/x""#),
        ] {
            let raw = format!("diff --git {names}\n@@ -1 +1 @@\n-a\n+b\n");
            let trimmed = trim_git_diff(&raw, Some(&args));
            assert_eq!(trimmed, format!("=== {name} ===\n@@ -1 +1 @@\n-a\n+b\n"));
        }
        // Git gives the names of a move in a submodule from the submodule's folder
        let raw = "Submodule lib 1..2:\ndiff --git a/lib/x b/lib/y\nrename from x\nrename to y\n";
        let trimmed = trim_git_diff(raw, Some(&args));
        assert!(trimmed.contains("=== lib/y ===\n"), "{trimmed}");
        // Its other files do not
        let raw = format!("{raw}diff --git a/m b/k b/m\nrename from m\nrename to k b/m\n");
        let trimmed = trim_git_diff(&raw, Some(&args));
        assert!(trimmed.contains("\n=== k b/m ===\n"), "{trimmed}");

        // A tag's message is not indented, and a merge's files have headers of their own
        let raw = "commit 1\n\ndiff --cc z.bin\nindex 1,2..3\nBinary files differ\ntag v3\n\nrename to foo\n";
        let trimmed = trim_git_diff(raw, Some(&args));
        assert!(trimmed.starts_with("commit 1\n"), "{trimmed}");
        assert!(!trimmed.contains("=== foo"), "{trimmed}");
    }

    #[test]
    fn a_header_line_that_says_more_than_the_heading_stays() {
        let args = ["diff".to_string()];
        let raw = "diff --git a/old b/new\nindex 1..2 100644\n--- a/old\n+++ b/new\n@@ -1 +1 @@\n-a\n+b\n";
        assert_eq!(
            trim_git_diff(raw, Some(&args)),
            "=== new ===\n--- a/old\n@@ -1 +1 @@\n-a\n+b\n"
        );
        // Only this line says that the file is a link
        let raw =
            "diff --git a/ln b/ln\nindex 1..2 120000\n--- a/ln\n+++ b/ln\n@@ -1 +1 @@\n-a\n+b\n";
        assert_eq!(
            trim_git_diff(raw, Some(&args)),
            "=== ln ===\nindex 1..2 120000\n@@ -1 +1 @@\n-a\n+b\n"
        );
    }

    #[test]
    fn a_conflict_in_a_merge_is_part_of_the_file() {
        let raw = "diff --git a/Cargo.lock b/Cargo.lock\nremerge CONFLICT (content): Merge conflict in Cargo.lock\nindex 1..2\n--- a/Cargo.lock\n+++ b/Cargo.lock\n@@ -1,2 +1 @@\n-a\n-b\n+c\n";
        let trimmed = trim_git_diff(raw, Some(&["show".to_string()]));
        assert!(
            trimmed.starts_with("=== Cargo.lock (skipped, +1/-2 "),
            "{trimmed}"
        );
        assert!(trimmed.contains("\nremerge CONFLICT"), "{trimmed}");
        assert!(!trimmed.contains("+c"), "{trimmed}");
    }

    #[test]
    fn a_skipped_file_is_counted() {
        let raw = "diff --git a/api.pb.go b/api.pb.go\nindex 1..2 100644\n--- a/api.pb.go\n+++ b/api.pb.go\n@@ -1,2 +1,3 @@\n same\n--- looks like a header\n+one\n+++ two\n\
diff --git a/logo.min.js b/logo.min.js\nBinary files a/logo.min.js and b/logo.min.js differ\n\
diff --git a/Cargo.lock b/Cargo.lock\n@@ -1 +1 @@\n-a\n+b\n\
diff --git a/ui.snap b/ui.snap\n@@ -1 +1 @@\n+shown\n";
        let trimmed = trim_git_diff(raw, Some(&["diff".to_string()]));
        for expected in [
            "=== api.pb.go (skipped, +2/-1 ",
            "=== logo.min.js (skipped, binary changed ",
            "=== Cargo.lock (skipped, +1/-1 ",
            "+shown",
        ] {
            assert!(trimmed.contains(expected), "{expected}: {trimmed}");
        }
        assert!(!trimmed.contains("looks like a header"), "{trimmed}");
        assert!(trim_git_diff(raw, None).contains("looks like a header"));
    }

    #[test]
    fn a_submodule_path_can_hold_the_dots_of_a_range() {
        for (rest, path) in [
            ("lib 1a2b..3c4d:", "lib"),
            ("a..b c 1a2b..3c4d (rewind):", "a..b c"),
            ("a..b contains modified content", "a..b"),
        ] {
            assert_eq!(submodule_path(rest), path);
        }
    }

    /// Each header line of a file is known as such, so what follows it is not taken for text
    /// around the diffs.
    #[test]
    fn a_deleted_file_and_a_merged_mode_are_part_of_their_diff() {
        let args = ["show".to_string()];
        let long: String = (0..200).map(|i| format!("-old {i}\n")).collect();
        let raw = format!(
            "diff --git a/f b/f\ndeleted file mode 100644\nindex 1..0\n--- a/f\n+++ /dev/null\n\
             @@ -1,200 +0,0 @@\n{long}"
        );
        let trimmed = trim_git_diff(&raw, Some(&args));
        assert!(
            trimmed.starts_with("=== f ===\ndeleted file mode 100644\n+++ /dev/null\n@@"),
            "{trimmed}"
        );
        assert!(trimmed.contains("more diff lines in f)"), "{trimmed}");
        let merge = "diff --cc f\nindex 1,2..3\nmode 100644,100644..100755\n--- a/f\n+++ b/f\n\
                     @@@ -1,1 -1,1 +1,1 @@@\n- a\n -b\n++c\n";
        let trimmed = trim_git_diff(merge, Some(&args));
        assert!(
            !trimmed.contains("--- a/f") && trimmed.ends_with("++c\n"),
            "{trimmed}"
        );
    }

    /// The command for a cut diff would show nothing more.
    #[test]
    fn a_lockfile_with_a_new_mode_or_name_only_is_whole() {
        let args = ["diff".to_string()];
        let mode = "old mode 100644\nnew mode 100755\n";
        let name = "similarity index 100%\nrename from a/Cargo.lock\nrename to b/Cargo.lock\n";
        for (names, lines, shown, file) in [
            ("a/Cargo.lock b/Cargo.lock", mode, mode, "Cargo.lock"),
            (
                "a/Cargo.lock b/Cargo.lock",
                name,
                "rename from a/Cargo.lock\nrename to b/Cargo.lock\n",
                "b/Cargo.lock",
            ),
        ] {
            let trimmed = trim_git_diff(&format!("diff --git {names}\n{lines}"), Some(&args));
            assert_eq!(
                trimmed.trim_end(),
                format!("=== {file} ===\n{shown}").trim_end()
            );
            // A changed one after it is still left out, and the only one named
            let raw = format!(
                "diff --git {names}\n{lines}diff --git a/yarn.lock b/yarn.lock\n\
                 index 1..2 100644\n--- a/yarn.lock\n+++ b/yarn.lock\n@@ -1 +1 @@\n-a\n+b\n"
            );
            let trimmed = trim_git_diff(&raw, Some(&args));
            assert!(trimmed.contains("yarn.lock (skipped, +1/-1 "), "{trimmed}");
            assert!(trimmed.contains("':(top,literal)yarn.lock'"), "{trimmed}");
        }
    }

    #[test]
    fn decides_what_it_shortens_from_the_options_only() {
        let args =
            |text: &str| -> Vec<String> { text.split_whitespace().map(String::from).collect() };
        for (text, shortened) in [
            ("log", true),
            ("log x", false),
            ("log -5", false),
            ("status", true),
            ("status -sb", false),
            ("status -uno", false),
            ("status -- -s", false),
            ("diff", true),
            ("diff --stat", false),
            ("diff --stat -- a", false),
            // Colored lines are not read, so they come out as they are
            ("diff --color", false),
            ("show --color=always HEAD", false),
            ("diff --color=never", true),
            ("diff --color=auto", true),
            ("diff -- --color", true),
            // After `--` a name is a path, even one that looks like an option
            ("diff -- --stat", true),
            ("show -- a:b", true),
            ("show --stat -- a", false),
            ("show HEAD:a", false),
            ("branch", false),
            ("", false),
            // A plain log runs a command of its own, without `-C dir`
            ("-C dir diff", true),
            ("-C dir show", true),
            ("-C a -C b diff", true),
            ("-C dir diff --stat", false),
            ("-C dir status", true),
            ("-C dir status -s", false),
            ("-C dir log", false),
            ("-C diff", false),
        ] {
            assert_eq!(shortens(&args(text)), shortened, "{text:?}");
        }
    }

    #[test]
    fn diff_check_only_resets_no_output_for_output_flags() {
        for (flags, check) in [
            ("-s -w", true),
            ("-s --color=never", true),
            ("-s --patch", false),
            ("-s --unified", false),
            ("-s -U3", false),
            ("-s --summary", false),
            ("-s --raw", false),
            ("-s --stat", false),
            ("-s --stat-width=80", false),
            ("-s --stat-count=1", false),
            ("--stat-width=80 -s", true),
            ("--stat -s", true),
        ] {
            let args = ["--exit-code"]
                .into_iter()
                .chain(flags.split_whitespace())
                .map(String::from)
                .collect::<Vec<_>>();
            assert_eq!(is_diff_check(&args), check, "{flags}");
        }
    }

    #[test]
    fn trims_diff_headers_and_skips_lockfiles() {
        let diff = "\
diff --git a/Cargo.lock b/Cargo.lock
index 111..222 100644
--- a/Cargo.lock
+++ b/Cargo.lock
@@ -1,3 +1,3 @@
-old
+new
diff --git a/src/lib.rs b/src/lib.rs
index 333..444 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,2 +1,2 @@
-let a = 1;
+let a = 2;
";
        let trimmed = trim_git_diff(diff, Some(&["diff".to_string()]));
        assert!(trimmed.contains("Cargo.lock (skipped"));
        assert!(!trimmed.contains("-old"));
        assert!(trimmed.contains("=== src/lib.rs ==="));
        assert!(trimmed.contains("+let a = 2;"));
        assert!(!trimmed.contains("index 333..444"));
    }

    #[test]
    fn recognizes_compact_show_args() {
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_string()).collect::<Vec<_>>();
        assert!(is_already_compact_show(&s(&["HEAD:src/main.rs"])));
        assert!(is_already_compact_show(&s(&["--stat", "HEAD"])));
        assert!(is_already_compact_show(&s(&["--format=%H", "HEAD"])));
        assert!(is_already_compact_show(&s(&["-s", "HEAD"])));
        assert!(is_already_compact_show(&s(&["--stdin"])));
        assert!(!is_already_compact_show(&s(&["HEAD"])));
        assert!(!is_already_compact_show(&s(&["abc123"])));
    }
}
