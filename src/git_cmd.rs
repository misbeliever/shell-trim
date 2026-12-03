use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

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
    let rest = args.get(1..).unwrap_or(&[]);
    match args.first().map(String::as_str) {
        Some("status") => !has_short_status_flag(rest),
        // Beyond a count, any argument says what the caller wants to see
        Some("log") => rest.is_empty() || is_commit_count(rest),
        Some("diff") => !is_already_compact_diff(rest),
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
    let subcmd = opts.args.first().map(|s| s.as_str()).unwrap_or("");
    let shorten = !opts.raw && shortens(&opts.args);

    if shorten && subcmd == "status" {
        return run_compact_status(opts);
    }

    if shorten && !opts.all && subcmd == "log" {
        return if opts.args.len() > 1 {
            run_counted_log(opts)
        } else {
            run_compact_log(opts)
        };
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
        let raw = String::from_utf8_lossy(&output.stdout);
        let has_diff =
            subcmd == "diff" || raw.starts_with("diff --git ") || raw.contains("\ndiff --git ");
        has_diff.then(|| trim_git_diff(&raw, opts.all))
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
        if a == "--short" || a == "--null" || a.starts_with("--porcelain") {
            return true;
        }
        if a.starts_with('-') && !a.starts_with("--") && a.len() > 1 {
            let rest = &a[1..];
            if rest.bytes().all(|b| b.is_ascii_alphabetic())
                && (rest.contains('s') || rest.contains('z'))
            {
                return true;
            }
        }
    }
    false
}

/// The arguments before `--`: after it they are paths, whatever they look like.
fn options(args: &[String]) -> impl Iterator<Item = &String> {
    args.iter().take_while(|a| *a != "--")
}

fn is_already_compact_diff(args: &[String]) -> bool {
    options(args).any(|a| {
        matches!(
            a.as_str(),
            "--stat" | "--shortstat" | "--numstat" | "--name-only" | "--name-status"
        )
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
    command
        .args(["status", "--porcelain=v1", "-b"])
        .args(&opts.args[1..]);
    let event = Some(("git", "git:status".to_string(), "git"));
    // The full output is never produced, so no savings are claimed
    git_tool(command, opts, event).run(Mode::Summary, |output, _| {
        let mut compact = format_porcelain_status(&String::from_utf8_lossy(&output.stdout));
        for state in operations_in_progress() {
            compact.push_str(&format!("state: {state} in progress\n"));
        }
        Some(compact)
    })
}

/// What porcelain output leaves out: an unfinished merge, rebase and the like.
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

pub fn format_porcelain_status(porcelain: &str) -> String {
    let mut branch = String::new();
    let mut staged: Vec<String> = Vec::new();
    let mut modified: Vec<String> = Vec::new();
    let mut untracked: Vec<String> = Vec::new();
    let mut conflicts: Vec<String> = Vec::new();

    for line in porcelain.lines() {
        if let Some(b) = line.strip_prefix("## ") {
            branch = b.to_string();
            continue;
        }
        if line.len() < 4 {
            continue;
        }
        let bytes = line.as_bytes();
        let x = bytes[0] as char;
        let y = bytes[1] as char;
        let path = line[3..].trim();

        if x == '?' && y == '?' {
            untracked.push(path.to_string());
        } else if x == 'U' || y == 'U' || (x == 'A' && y == 'A') || (x == 'D' && y == 'D') {
            conflicts.push(format!("{x}{y} {path}"));
        } else {
            if x != ' ' {
                staged.push(format!("{x} {path}"));
            }
            if y != ' ' {
                modified.push(format!("{y} {path}"));
            }
        }
    }

    let mut out = Vec::new();
    let is_clean =
        staged.is_empty() && modified.is_empty() && untracked.is_empty() && conflicts.is_empty();

    if !branch.is_empty() {
        if is_clean {
            out.push(format!("branch: {branch} (clean)"));
        } else {
            out.push(format!("branch: {branch}"));
        }
    } else if is_clean {
        out.push("clean".to_string());
    }

    if !conflicts.is_empty() {
        out.push(format_group("conflicts", &conflicts, 20));
    }
    if !staged.is_empty() {
        out.push(format_group("staged", &staged, 25));
    }
    if !modified.is_empty() {
        out.push(format_group("modified", &modified, 25));
    }
    if !untracked.is_empty() {
        out.push(format_group("untracked", &untracked, 20));
    }

    let mut s = out.join("\n");
    s.push('\n');
    s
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

/// As many commits as were asked for, each with a one-line header and its whole message.
// shortcut: a configured `format.pretty` shorter than git's default is overridden too;
// read the setting first if anyone relies on it
fn run_counted_log(opts: &ExecTrimOptions) -> Result<ExitCode, String> {
    let mut command = Command::new("git");
    command
        .args(["log", "--no-show-signature", "--notes", "--date=short"])
        .arg("--format=commit %h %ad %aN%n%B%N")
        .args(&opts.args[1..]);
    let event = Some(("git", "git:log".to_string(), "git"));
    // The full log is never produced, so no savings are claimed
    git_tool(command, opts, event).run(Mode::Summary, |output, _| {
        (!output.stdout.is_empty()).then(|| {
            format!(
                "{}[trm: short commit headers — 'trm git --raw log …' for full]\n",
                String::from_utf8_lossy(&output.stdout)
            )
        })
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
    Some(format!(
        "{}[trm: showing the newest {PLAIN_LOG_COMMITS} commits — 'trm git --raw log' for the full list]\n",
        String::from_utf8_lossy(&shown)
    ))
}

fn is_lockfile(path: &str) -> bool {
    let name = std::path::Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path);
    LOCKFILES.contains(&name) || name.ends_with(".min.js") || name.ends_with(".min.css")
}

pub fn trim_git_diff(raw: &str, show_all: bool) -> String {
    let mut out = Vec::new();
    let mut cur_file = String::new();
    let mut skipping_file = false;
    let mut in_hunk = false;
    let mut file_lines_shown = 0usize;
    let mut file_lines_omitted = 0usize;

    let flush_omitted = |out: &mut Vec<String>, file: &str, omitted: &mut usize| {
        if *omitted > 0 {
            out.push(format!(
                "… (+{} more diff lines in {file} — pass --all or --raw)",
                *omitted
            ));
            *omitted = 0;
        }
    };

    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            flush_omitted(&mut out, &cur_file, &mut file_lines_omitted);
            // Extract `b/path` from `a/path b/path`
            cur_file = rest
                .rsplit_once(" b/")
                .map(|(_, b)| b.to_string())
                .unwrap_or_else(|| rest.to_string());
            file_lines_shown = 0;
            in_hunk = false;
            if !show_all && is_lockfile(&cur_file) {
                skipping_file = true;
                out.push(format!(
                    "=== {cur_file} (skipped — lockfile/minified, pass --raw to view) ==="
                ));
            } else {
                skipping_file = false;
                out.push(format!("=== {cur_file} ==="));
            }
            continue;
        }

        // A skipped file still shows that it was created, removed or changed mode
        let mode_line = [
            "old mode ",
            "new mode ",
            "new file mode ",
            "deleted file mode ",
        ]
        .iter()
        .any(|p| line.starts_with(p));
        if skipping_file {
            if mode_line {
                out.push(line.to_string());
            }
            continue;
        }

        in_hunk |= line.starts_with("@@");
        // Drop noisy file headers. Inside a hunk the same text is a changed line
        if !in_hunk
            && (line.starts_with("index ")
                || line.starts_with("--- a/")
                || line.starts_with("+++ b/"))
        {
            continue;
        }

        if !show_all && file_lines_shown >= MAX_DIFF_LINES_PER_FILE {
            file_lines_omitted += 1;
            continue;
        }

        out.push(line.to_string());
        file_lines_shown += 1;
    }

    flush_omitted(&mut out, &cur_file, &mut file_lines_omitted);

    if out.is_empty() {
        return raw.to_string();
    }
    let mut s = out.join("\n");
    s.push('\n');
    s
}

#[cfg(test)]
mod tests {
    use super::*;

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
        ] {
            assert_eq!(shortens(&args(text)), shortened, "{text:?}");
        }
    }

    #[test]
    fn compacts_porcelain_status() {
        let p = "## main...origin/main [ahead 1]\nM  src/main.rs\n M src/cli.rs\n?? notes.txt\n";
        let s = format_porcelain_status(p);
        assert!(s.contains("branch: main...origin/main [ahead 1]"));
        assert!(s.contains("staged (1): M src/main.rs"));
        assert!(s.contains("modified (1): M src/cli.rs"));
        assert!(s.contains("untracked (1): notes.txt"));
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
        let trimmed = trim_git_diff(diff, false);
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
    }
}
