use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};

use crate::cli::ExecTrimOptions;
use crate::wrap::{Mode, Tool};

const MAX_DIFF_LINES_PER_FILE: usize = 120;
const PLAIN_LOG_COMMITS: usize = 20;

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
    if skip > 0 {
        // Only diff and show hand git every argument; status and log run git of their own
        let verb = args.get(skip).map(String::as_str);
        return matches!(verb, Some("diff" | "show")) && shortens(&args[skip..]);
    }
    let rest = args.get(1..).unwrap_or(&[]);
    match args.first().map(String::as_str) {
        Some("status") => !has_short_status_flag(rest),
        // Beyond a count, any argument says what the caller wants to see
        Some("log") => rest.is_empty() || is_commit_count(rest),
        Some("diff") => !is_diff_check(rest) && !is_already_compact_diff(rest),
        Some("show") => !is_already_compact_show(rest),
        _ => false,
    }
}

/// Whether these are one commit limit and nothing else.
fn is_commit_count(args: &[String]) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match args {
        [flag, count] => matches!(flag.as_str(), "-n" | "--max-count") && digits(count),
        [one] => one
            .strip_prefix("--max-count=")
            .or_else(|| one.strip_prefix("-n"))
            .or_else(|| one.strip_prefix('-'))
            .is_some_and(digits),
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

    if shorten && subcmd == "status" {
        return run_compact_status(opts);
    }

    if shorten && !opts.all && subcmd == "log" {
        if opts.args.len() == 1 {
            return run_compact_log(opts);
        }
        if counted_log_is_shorter() {
            return run_counted_log(opts);
        }
    }

    let mut command = Command::new("git");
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
    git_tool(command, opts, event).run(Mode::Stdout, |output, _| {
        // Decoding would change a line that is not UTF-8
        let raw = std::str::from_utf8(&output.stdout).ok()?;
        let has_diff =
            subcmd == "diff" || raw.starts_with("diff --git ") || raw.contains("\ndiff --git ");
        has_diff.then(|| trim_git_diff(raw, (!opts.all).then_some(&opts.args)))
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

fn has_short_status_flag(args: &[String]) -> bool {
    for a in args {
        if a == "--" {
            break;
        }
        // A format of the caller's own, or output that does not parse as the short form
        // (long form, `!!` entries, usage text, manual) or that it leaves out (the staged
        // diff, the stash count). Git takes unique prefixes of long
        // names
        let name = a.split('=').next().unwrap_or(a);
        if name.len() > 2
            && [
                "--short",
                "--null",
                "--porcelain",
                "--ignored",
                "--long",
                "--no-long",
                "--no-porcelain",
                "--no-short",
                "--help-all",
                "--verbose",
                "--show-stash",
            ]
            .iter()
            .any(|full| full.starts_with(name))
        {
            return true;
        }
        // No value of `-u` or `-M` that git takes holds one of these letters, except
        // `-ufalse`, and running git as it is stays right for that one
        if a.starts_with('-') && !a.starts_with("--") && a.contains(['s', 'z', 'h', 'v']) {
            return true;
        }
    }
    false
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

/// Summaries, binary patches, and diffs whose lines do not start with what was done to them.
fn is_already_compact_diff(args: &[String]) -> bool {
    options(args).any(|a| {
        matches!(
            a.as_str(),
            "--stat" | "--shortstat" | "--numstat" | "--name-only" | "--name-status"
        ) || a.starts_with("--word-diff")
            || a.starts_with("--color-words")
            || a.starts_with("--output-indicator")
            || a == "--binary"
    })
}

fn is_already_compact_show(args: &[String]) -> bool {
    is_already_compact_diff(args)
        || options(args).any(|a| {
            a == "-s"
                || a == "--no-patch"
                || a == "--oneline"
                || a.starts_with("--format")
                || a.starts_with("--pretty")
                || (!a.starts_with('-') && a.contains(':'))
        })
}

fn run_compact_status(opts: &ExecTrimOptions) -> Result<ExitCode, String> {
    let mut command = Command::new("git");
    // The short form names paths as plain `git status` does: from the current directory,
    // or from the root with `status.relativePaths` off. Porcelain always uses the root
    command
        .args(["-c", "color.status=false", "status", "--short", "-b"])
        .args(&opts.args[1..]);
    let event = Some(("git", "git:status".to_string(), "git"));
    let settings = StatusSettings::start();
    // The full output is never produced, so no savings are claimed
    git_tool(command, opts, event).run(Mode::Summary, |output, _| {
        let see_all = match opts.args.len() {
            _ if opts.all => None,
            1 => Some("trm git --all status"),
            _ => Some("trm git --all status …"),
        };
        let short = String::from_utf8_lossy(&output.stdout);
        let (untracked, stash) = settings.finish();
        let args = &opts.args[1..];
        let unlisted = !untracked_option(args).unwrap_or(untracked);
        let mut compact = format_short_status(&short, see_all, unlisted);
        let no_stash = |a: &String| a.len() > "--no-sho".len() && "--no-show-stash".starts_with(a);
        if stash && !options(args).any(no_stash) {
            let count = stash_count();
            if count > 0 {
                compact.push_str(&format!("stash: {count}\n"));
            }
        }
        for state in operations_in_progress() {
            compact.push_str(&format!("state: {state} in progress\n"));
        }
        Some(compact)
    })
}

/// Whether git takes a value of `-u`, or of a setting, for "no".
fn is_off(value: &str) -> bool {
    let value = value.to_ascii_lowercase();
    // Git reads `00` and `0k` as numbers
    let number = value.trim_start_matches(['+', '-', '0', 'x']);
    matches!(&*value, "no" | "false" | "off") || matches!(number, "" | "k" | "m" | "g")
}

/// Whether the arguments of `git status` say to list untracked files or not, if they do.
fn untracked_option(args: &[String]) -> Option<bool> {
    let mut listed = None;
    for arg in options(args).take_while(|a| *a != "--end-of-options") {
        if let Some(long) = arg.strip_prefix("--") {
            let (name, value) = match long.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (long, None),
            };
            if name.starts_with('u') && "untracked-files".starts_with(name) {
                listed = Some(!value.is_some_and(is_off));
            } else if name.starts_with("no-u") && "no-untracked-files".starts_with(name) {
                listed = None;
            }
        } else if let Some(at) = arg.strip_prefix('-').and_then(|short| short.find('u')) {
            // The rest of a bundle such as `-buno` is the value
            let value = &arg[at + 2..];
            listed = Some(value.is_empty() || !is_off(value));
        }
    }
    listed
}

/// Settings of `git status` that the short form ignores or does not mention.
struct StatusSettings(Option<Child>);

impl StatusSettings {
    /// Reads them while `git status` runs.
    fn start() -> Self {
        let child = Command::new("git")
            .args(["config", "-z", "--get-regexp"])
            .arg(r"^status\.(showuntrackedfiles|showstash)$")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        Self(child.ok())
    }

    /// Whether untracked files are listed, and stashes counted.
    fn finish(self) -> (bool, bool) {
        let (mut untracked, mut stash) = (true, false);
        let out = self.0.and_then(|child| child.wait_with_output().ok());
        let out = out.map(|out| out.stdout).unwrap_or_default();
        for entry in String::from_utf8_lossy(&out).split_terminator('\0') {
            // A name alone means yes. The last entry counts
            let (name, on) = match entry.split_once('\n') {
                Some((name, value)) => (name, !is_off(value)),
                None => (entry, true),
            };
            if name == "status.showstash" {
                stash = on;
            } else {
                untracked = on;
            }
        }
        (untracked, stash)
    }
}

fn stash_count() -> usize {
    Command::new("git")
        .args(["stash", "list", "--format=%H"])
        .output()
        .map_or(0, |out| out.stdout.iter().filter(|&&b| b == b'\n').count())
}

/// What the short form leaves out: an unfinished merge, rebase and the like.
fn operations_in_progress() -> Vec<&'static str> {
    let Some(dir) = status_git_dir() else {
        return Vec::new();
    };
    [
        ("MERGE_HEAD", "merge"),
        ("rebase-merge", "rebase"),
        ("rebase-apply/rebasing", "rebase"),
        ("rebase-apply/applying", "am"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
        ("BISECT_LOG", "bisect"),
    ]
    .into_iter()
    .filter(|(marker, _)| dir.join(marker).exists())
    .map(|(_, name)| name)
    .collect()
}

fn status_git_dir() -> Option<PathBuf> {
    let local = Path::new(".git");
    // Let Git resolve discovery overrides, gitfiles, and unusual repository layouts.
    if !std::env::vars_os().any(|(key, _)| key.as_encoded_bytes().starts_with(b"GIT_"))
        && local.symlink_metadata().is_ok_and(|meta| meta.is_dir())
        // Looking up "." also requires permission to traverse the directory.
        && local.join("objects/.").is_dir()
        && local.join("refs/.").is_dir()
        && !local.join("commondir").exists()
        && let Ok(head) = std::fs::read_to_string(local.join("HEAD"))
        && head
            .trim_end()
            .strip_prefix("ref: refs/")
            .is_some_and(|name| !name.is_empty())
    {
        return Some(local.to_path_buf());
    }

    let out = Command::new("git")
        .args(["rev-parse", "--git-dir"])
        .output()
        .ok()?;
    let dir = String::from_utf8_lossy(&out.stdout);
    let dir = dir.trim_end_matches(['\r', '\n']);
    (out.status.success() && !dir.is_empty()).then(|| PathBuf::from(dir))
}

/// The groups, with long lists cut and `see_all` named as the command that shows them
/// whole. Without it every entry is shown. `unlisted`: git was told to leave out untracked
/// files.
pub fn format_short_status(short: &str, see_all: Option<&str>, unlisted: bool) -> String {
    let mut branch = String::new();
    let mut staged: Vec<String> = Vec::new();
    let mut modified: Vec<String> = Vec::new();
    let mut untracked: Vec<String> = Vec::new();
    let mut conflicts: Vec<String> = Vec::new();

    for line in short.lines() {
        if let Some(b) = line.strip_prefix("## ") {
            branch = b.to_string();
            continue;
        }
        if line.len() < 4 {
            continue;
        }
        let bytes = line.as_bytes();
        let x = bytes[0] as char;
        let y = match bytes[1] {
            // Changed or untracked files inside a submodule
            b'm' => 'M',
            b'?' if x != '?' => 'M',
            y => y as char,
        };
        let Some(path) = line.get(3..) else {
            continue;
        };

        if x == '!' && y == '!' {
            continue;
        } else if x == '?' && y == '?' {
            untracked.push(path.to_string());
        } else if x == 'U' || y == 'U' || (x == 'A' && y == 'A') || (x == 'D' && y == 'D') {
            conflicts.push(format!("{x}{y} {path}"));
        } else {
            if x != ' ' {
                staged.push(format!("{x} {path}"));
            }
            if y != ' ' {
                // A change after a staged rename is to the file under its new name
                let path = if matches!(x, 'R' | 'C') && !matches!(y, 'R' | 'C') {
                    renamed_to(path)
                } else {
                    path
                };
                modified.push(format!("{y} {path}"));
            }
        }
    }

    let mut out = Vec::new();
    let is_clean =
        staged.is_empty() && modified.is_empty() && untracked.is_empty() && conflicts.is_empty();

    let clean = if unlisted {
        "no tracked changes"
    } else {
        "clean"
    };
    if !branch.is_empty() {
        if is_clean {
            out.push(format!("branch: {branch} ({clean})"));
        } else {
            out.push(format!("branch: {branch}"));
        }
    } else if is_clean {
        out.push(clean.to_string());
    }

    let mut cut = false;
    for (label, items, cap) in [
        ("conflicts", &conflicts, 20),
        ("staged", &staged, 25),
        ("modified", &modified, 25),
        ("untracked", &untracked, 20),
    ] {
        let cap = if see_all.is_some() { cap } else { usize::MAX };
        cut |= items.len() > cap;
        if !items.is_empty() {
            out.push(format_group(label, items, cap));
        }
    }
    if unlisted {
        out.push("untracked: not listed".to_string());
    }
    if let Some(command) = see_all.filter(|_| cut) {
        out.push(format!("[trm: lists cut — '{command}' for all files]"));
    }

    let mut s = out.join("\n");
    s.push('\n');
    s
}

/// The second name of `old -> new`. Git quotes a name that has a space of its own.
fn renamed_to(path: &str) -> &str {
    let (mut quoted, mut escaped) = (false, false);
    for (at, c) in path.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '"' => quoted = !quoted,
            ' ' if !quoted => return path[at..].strip_prefix(" -> ").unwrap_or(path),
            _ => {}
        }
    }
    path
}

fn format_group(label: &str, items: &[String], cap: usize) -> String {
    let shown: Vec<&str> = items.iter().take(cap).map(|s| s.as_str()).collect();
    if items.len() > cap {
        format!(
            "{label} ({}): {}, … (+{} more)",
            items.len(),
            shown.join(", "),
            items.len() - cap
        )
    } else {
        format!("{label} ({}): {}", items.len(), shown.join(", "))
    }
}

fn run_compact_log(opts: &ExecTrimOptions) -> Result<ExitCode, String> {
    let mut command = Command::new("git");
    // One commit more than is shown tells whether the list was cut. A signature check
    // would add lines of its own
    command
        .args(["log", "--oneline", "--no-show-signature", "-n"])
        .arg((PLAIN_LOG_COMMITS + 1).to_string());
    let event = Some(("git", "git:log".to_string(), "git"));
    // The full log is never produced, so no savings are claimed
    git_tool(command, opts, event).run(Mode::Summary, |output, _| cut_log(&output.stdout))
}

/// Whether the one-line header beats the format git would use. A configured `short` or
/// one-line format is smaller still, and what another one holds is unknown.
fn counted_log_is_shorter() -> bool {
    // Git resolves its global, local and included settings. Unset prints nothing
    Command::new("git")
        .args(["config", "--get", "format.pretty"])
        .output()
        .is_ok_and(|out| {
            matches!(
                out.stdout.trim_ascii(),
                b"" | b"medium" | b"full" | b"fuller" | b"raw"
            )
        })
}

/// As many commits as were asked for, each with a one-line header and its whole message.
fn run_counted_log(opts: &ExecTrimOptions) -> Result<ExitCode, String> {
    let mut command = Command::new("git");
    command
        .args(["log", "--no-show-signature", "--notes", "--date=short"])
        .arg("--format=commit %h %ad %aN%n%B%N")
        .args(&opts.args[1..]);
    let event = Some(("git", "git:log".to_string(), "git"));
    // The full log is never produced, so no savings are claimed
    git_tool(command, opts, event).run(Mode::Summary, |output, _| {
        const NOTICE: &str = "[trm: short commit headers — 'trm git --raw log …' for full]";
        match std::str::from_utf8(&output.stdout) {
            Ok("") => None,
            Ok(log) => Some(format!("{log}{NOTICE}\n")),
            // Another output encoding: the bytes are printed as git wrote them
            Err(_) => {
                eprintln!("{NOTICE}");
                None
            }
        }
    })
}

/// The first commits and a notice, or `None` when every line is shown as it is.
fn cut_log(oneline: &[u8]) -> Option<String> {
    let mut lines = oneline.split_inclusive(|&b| b == b'\n');
    let shown: Vec<u8> = lines
        .by_ref()
        .take(PLAIN_LOG_COMMITS)
        .flatten()
        .copied()
        .collect();
    lines.next()?;
    let notice = |count| {
        format!("[trm: showing the newest {count} commits — 'trm git --raw log' for the full list]")
    };
    match String::from_utf8(shown) {
        Ok(shown) => Some(format!("{shown}{}\n", notice(PLAIN_LOG_COMMITS))),
        // Another output encoding: every commit read is printed as git wrote it
        Err(_) => {
            eprintln!("{}", notice(PLAIN_LOG_COMMITS + 1));
            None
        }
    }
}

fn is_skipped_file(path: &str) -> bool {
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
}

impl Skipped {
    fn finish(self, out: &mut [String], file: &str) {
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

/// Whether a line between hunks is still part of the file's diff. `headers`: no hunk yet.
fn is_file_line(line: &str, headers: bool) -> bool {
    let starts = |prefixes: &[&str]| prefixes.iter().any(|p| line.starts_with(p));
    starts(&["diff --git ", "@@ ", "\\"])
        || headers
            && (starts(&MODE_LINES)
                || starts(&[
                    "index ",
                    "--- ",
                    "+++ ",
                    "similarity index ",
                    "dissimilarity index ",
                    "Binary files ",
                ]))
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
        matches!(a.as_str(), "-" | "--stdin")
            || ["/dev/", "/proc/", "/tmp/zsh"]
                .iter()
                .any(|p| a.strip_prefix("-O").unwrap_or(a).starts_with(p))
    };
    if args.iter().any(read_once) {
        return format!(
            "[trm: diff cut — run it again as `trm git --all {} …`]",
            args[skip]
        );
    }
    let quoted = |args: &[String]| -> String {
        args.iter()
            .map(|a| format!(" {}", quote_argument(a)))
            .collect()
    };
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
    let folder = args[..skip]
        .chunks(2)
        .fold(PathBuf::new(), |folder, pair| folder.join(&pair[1]));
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
        !walks
            && !a.contains(['*', '?', '[', ':'])
            && (separated || folder.join(a).symlink_metadata().is_err())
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

fn quote_argument(argument: &str) -> String {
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
    let mut submodule: Option<&str> = None;
    let mut cut: Vec<(String, bool)> = Vec::new();
    let mut skipping: Option<Skipped> = None;
    // Between a file's `diff` line and its first hunk
    let mut headers = false;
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
        } else if in_file && !is_file_line(line, headers) {
            if let Some(skipped) = skipping.take() {
                skipped.finish(&mut out, &cur_file);
            }
            flush_omitted(&mut out, &cur_file, &mut file_lines_omitted);
            in_file = false;
            headers = false;
        }

        if let Some(rest) = line.strip_prefix("diff --git ") {
            if let Some(skipped) = skipping.take() {
                skipped.finish(&mut out, &cur_file);
            }
            flush_omitted(&mut out, &cur_file, &mut file_lines_omitted);
            in_submodule = submodule.is_some_and(|path| rest.contains(&format!("{path}/")));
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
            headers = true;
            in_file = true;
            if !show_all && is_skipped_file(&cur_file) {
                cut.push((cur_file.clone(), same_name));
                skipping = Some(Skipped {
                    at: out.len(),
                    added: 0,
                    removed: 0,
                    binary: false,
                });
                out.push(String::new());
            } else {
                name_line = out.len();
                out.push(format!("=== {cur_file} ==="));
            }
            continue;
        }

        // A merge's combined diff has headers of its own
        headers |= line.starts_with("diff --cc ") || line.starts_with("diff --combined ");
        let was_header = headers;
        if !in_body && line.starts_with("@@") {
            headers = false;
            hunk = hunk_size(line).unwrap_or_default();
        }

        if !in_body {
            // With `--no-prefix` the two names are not `a/` and `b/` of one file, and a file
            // of a submodule has no path in this repository
            let moved = headers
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
                .filter(|_| headers && in_file && !in_submodule);
            if let Some(name) = new_name {
                cur_file = name.to_string();
                if skipping.is_none() {
                    out[name_line] = format!("=== {cur_file} ===");
                } else if let Some(last) = cut.last_mut() {
                    last.0.clone_from(&cur_file);
                }
            }
            // `Submodule path 1a2b..3c4d:`
            if let Some(rest) = line.strip_prefix("Submodule ") {
                submodule = Some(rest.rsplit_once(' ').map_or("", |(path, _)| path));
            }
        }

        if let Some(skipped) = &mut skipping {
            // A skipped file still shows what happened to the file itself
            if !in_body && MODE_LINES.iter().any(|p| line.starts_with(p)) {
                out.push(line.to_string());
            }
            skipped.added += usize::from(added);
            skipped.removed += usize::from(removed);
            skipped.binary |= !in_body && line.starts_with("Binary files ");
            continue;
        }

        // Drop noisy file headers. Anywhere else the same text is content
        if was_header
            && (line.starts_with("index ")
                || line.starts_with("--- a/")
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
        skipped.finish(&mut out, &cur_file);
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
    fn decides_what_it_shortens_from_the_options_only() {
        let args =
            |text: &str| -> Vec<String> { text.split_whitespace().map(String::from).collect() };
        for (text, shortened) in [
            ("log", true),
            ("log x", false),
            ("status", true),
            ("status -sb", false),
            ("status -- -s", true),
            ("diff", true),
            ("diff --stat", false),
            ("diff --stat -- a", false),
            // After `--` a name is a path, even one that looks like an option
            ("diff -- --stat", true),
            ("show -- a:b", true),
            ("show --stat -- a", false),
            ("show HEAD:a", false),
            ("branch", false),
            ("", false),
            // `-C dir` stays on the diff and show path, which hands git every argument
            ("-C dir diff", true),
            ("-C dir show", true),
            ("-C a -C b diff", true),
            ("-C dir diff --stat", false),
            ("-C dir status", false),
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
    fn compacts_short_status() {
        let p = "## main...origin/main [ahead 1]\nM  src/main.rs\n M src/cli.rs\n?? notes.txt\n";
        let s = format_short_status(p, None, false);
        assert!(s.contains("branch: main...origin/main [ahead 1]"));
        assert!(s.contains("staged (1): M src/main.rs"));
        assert!(s.contains("modified (1): M src/cli.rs"));
        assert!(s.contains("untracked (1): notes.txt"));
    }

    #[test]
    fn a_change_after_a_staged_rename_names_the_new_file_only() {
        for (entry, name) in [
            ("old -> new", "new"),
            (r#""a -> b" -> "c -> ""#, r#""c -> ""#),
            (r#""q\" -> x" -> c"#, "c"),
        ] {
            let s = format_short_status(&format!("RM {entry}\n"), None, false);
            assert_eq!(
                s,
                format!("staged (1): R {entry}\nmodified (1): M {name}\n")
            );
        }
        // An `add -N` file found to be a rename has nothing staged
        let s = format_short_status(" R old -> new\n", None, false);
        assert_eq!(s, "modified (1): R old -> new\n");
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
        assert!(!is_already_compact_show(&s(&["HEAD"])));
        assert!(!is_already_compact_show(&s(&["abc123"])));
    }

    #[test]
    fn recognizes_machine_readable_status_flags() {
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_string()).collect::<Vec<_>>();
        assert!(has_short_status_flag(&s(&["-z"])));
        assert!(has_short_status_flag(&s(&["-sz"])));
        assert!(has_short_status_flag(&s(&["-uall", "-z"])));
        assert!(has_short_status_flag(&s(&["--null"])));
        assert!(has_short_status_flag(&s(&["--porcelain=v2"])));
        assert!(has_short_status_flag(&s(&["-s"])));
        assert!(!has_short_status_flag(&s(&["-b"])));
        assert!(!has_short_status_flag(&s(&["--", "-z"])));
        // Output that parsing the short form would misread goes to git as it is
        assert!(has_short_status_flag(&s(&["--ignored"])));
        assert!(has_short_status_flag(&s(&["--ignored=matching"])));
        assert!(has_short_status_flag(&s(&["--igno"])));
        assert!(has_short_status_flag(&s(&["--long"])));
        assert!(has_short_status_flag(&s(&["--no-porcelain"])));
        assert!(has_short_status_flag(&s(&["--no-short"])));
        assert!(has_short_status_flag(&s(&["--no-long"])));
        assert!(has_short_status_flag(&s(&["--no-lon"])));
        assert!(has_short_status_flag(&s(&["--porc=v2"])));
        assert!(has_short_status_flag(&s(&["--sho"])));
        assert!(has_short_status_flag(&s(&["--nul"])));
        for help in ["-h", "-bh", "-bh1", "-h=1", "--help", "--help-all"] {
            assert!(has_short_status_flag(&s(&[help])), "{help}");
        }
        assert!(has_short_status_flag(&s(&["-uno", "-h"])));
        assert!(!has_short_status_flag(&s(&["--", "-h"])));
        assert!(!has_short_status_flag(&s(&["-unormal", "-M50%"])));
        assert!(!has_short_status_flag(&s(&["--ignore-submodules"])));
        assert!(!has_short_status_flag(&s(&["--untracked-files=no"])));
    }

    #[test]
    fn ignored_entries_are_not_reported_as_changes() {
        let out = format_short_status("## main\n!! target/\n", None, false);
        assert!(!out.contains("target/"), "{out}");
    }
}
