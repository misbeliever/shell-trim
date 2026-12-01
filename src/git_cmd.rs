use std::io::{self, Write};
use std::process::{Command, ExitCode, Stdio};

use crate::cli::ExecTrimOptions;
use crate::telemetry;

const MAX_DIFF_LINES_PER_FILE: usize = 120;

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

pub fn run(opts: &ExecTrimOptions) -> Result<ExitCode, String> {
    let subcmd = opts.args.first().map(|s| s.as_str()).unwrap_or("");

    if !opts.raw && subcmd == "status" && !has_short_status_flag(&opts.args[1..]) {
        return run_compact_status(opts);
    }

    // A requested count is a request for those commits in full
    if !opts.raw
        && subcmd == "log"
        && !has_custom_log_format(&opts.args[1..])
        && !has_log_limit(&opts.args[1..])
    {
        return run_compact_log(opts);
    }

    let output = Command::new("git")
        .stdin(Stdio::inherit())
        .args(&opts.args)
        .output()
        .map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                "'git' not found in PATH".to_string()
            } else {
                format!("failed to run git: {e}")
            }
        })?;

    if !output.stderr.is_empty() {
        let _ = io::stderr().write_all(&output.stderr);
    }

    let code = output.status.code().unwrap_or(1);
    crate::cli::hint_after_failure("git", &opts.args, code, &output.stderr);
    if output.stdout.is_empty() {
        return Ok(ExitCode::from(code as u8));
    }

    let raw_bytes = output.stdout.len();

    let may_trim_diff = !opts.raw
        && ((subcmd == "diff" && !is_already_compact_diff(&opts.args[1..]))
            || (subcmd == "show" && !is_already_compact_show(&opts.args[1..])));

    let (trimmed_opt, eff_mode) = if may_trim_diff {
        let raw_str = String::from_utf8_lossy(&output.stdout);
        let should_trim = subcmd == "diff"
            || raw_str.starts_with("diff --git ")
            || raw_str.contains("\ndiff --git ");
        if should_trim {
            let trimmed = trim_git_diff(&raw_str, opts.all);
            if trimmed.len() >= raw_bytes {
                (None, "raw")
            } else {
                (Some(trimmed), if opts.all { "all" } else { "trimmed" })
            }
        } else {
            (None, "raw")
        }
    } else {
        (None, "raw")
    };

    let out_bytes = match trimmed_opt {
        Some(ref rendered) => {
            crate::output::write(rendered.as_bytes())?;
            rendered.len()
        }
        None => {
            crate::output::write(&output.stdout)?;
            raw_bytes
        }
    };

    if opts.log_stats && matches!(subcmd, "diff" | "status" | "log" | "show") {
        let key = format!("git:{subcmd}");
        let req_mode = if opts.raw {
            "raw"
        } else if opts.all {
            "all"
        } else {
            "auto"
        };
        let total_lines = raw_bytes_lines(&output.stdout);
        telemetry::log_cmd_event(
            "git",
            &key,
            telemetry::command_fingerprint("git", &opts.args),
            "git",
            req_mode,
            eff_mode,
            total_lines,
            raw_bytes,
            out_bytes,
        );
    }

    Ok(ExitCode::from(code as u8))
}

fn raw_bytes_lines(b: &[u8]) -> usize {
    b.iter().filter(|&&x| x == b'\n').count().max(1)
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

fn has_custom_log_format(args: &[String]) -> bool {
    args.iter().any(|a| {
        a == "--oneline"
            || a == "-p"
            || a == "--patch"
            || a == "--stat"
            || a.starts_with("--format")
            || a.starts_with("--pretty")
    })
}

fn has_log_limit(args: &[String]) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    args.iter().take_while(|a| *a != "--").any(|a| {
        a == "-n"
            || a.starts_with("--max-count")
            || a.strip_prefix("-n").is_some_and(digits)
            || a.strip_prefix('-').is_some_and(digits)
    })
}

fn is_already_compact_diff(args: &[String]) -> bool {
    args.iter().any(|a| {
        matches!(
            a.as_str(),
            "--stat" | "--shortstat" | "--numstat" | "--name-only" | "--name-status"
        )
    })
}

fn is_already_compact_show(args: &[String]) -> bool {
    is_already_compact_diff(args)
        || args.iter().any(|a| {
            a == "-s"
                || a == "--no-patch"
                || a == "--oneline"
                || a.starts_with("--format")
                || a.starts_with("--pretty")
                || (!a.starts_with('-') && a.contains(':'))
        })
}

fn run_compact_status(opts: &ExecTrimOptions) -> Result<ExitCode, String> {
    let extra_args = &opts.args[1..];
    let porcelain = Command::new("git")
        .arg("status")
        .args(["--porcelain=v1", "-b"])
        .args(extra_args)
        .output()
        .map_err(|e| format!("failed to run git status: {e}"))?;

    if !porcelain.stderr.is_empty() {
        let _ = io::stderr().write_all(&porcelain.stderr);
    }
    let code = porcelain.status.code().unwrap_or(1);
    crate::cli::hint_after_failure("git", &opts.args, code, &porcelain.stderr);
    if code != 0 {
        return Ok(ExitCode::from(code as u8));
    }

    let raw_porcelain = String::from_utf8_lossy(&porcelain.stdout);
    let mut compact = format_porcelain_status(&raw_porcelain);
    for state in operations_in_progress() {
        compact.push_str(&format!("state: {state} in progress\n"));
    }

    // Estimate standard `git status` byte length from porcelain output to avoid running `git status` a second time
    let baseline_bytes = if opts.log_stats {
        estimate_verbose_status_bytes(&raw_porcelain).max(compact.len())
    } else {
        compact.len()
    };

    crate::output::write(compact.as_bytes())?;

    if opts.log_stats {
        let eff = if compact.len() < baseline_bytes {
            "trimmed"
        } else {
            "raw"
        };
        telemetry::log_cmd_event(
            "git",
            "git:status",
            telemetry::command_fingerprint("git", &opts.args),
            "git",
            "auto",
            eff,
            compact.lines().count().max(1),
            baseline_bytes,
            compact.len(),
        );
    }

    Ok(ExitCode::SUCCESS)
}

/// What porcelain output leaves out: an unfinished merge, rebase and the like.
fn operations_in_progress() -> Vec<&'static str> {
    // This worktree's own git directory
    let Ok(out) = Command::new("git")
        .args(["rev-parse", "--git-dir"])
        .output()
    else {
        return Vec::new();
    };
    let dir = String::from_utf8_lossy(&out.stdout);
    let dir = std::path::Path::new(dir.trim_end_matches(['\r', '\n']));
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

fn estimate_verbose_status_bytes(porcelain: &str) -> usize {
    let mut branch_len = 0usize;
    let mut staged_bytes = 0usize;
    let mut modified_bytes = 0usize;
    let mut untracked_bytes = 0usize;
    let mut conflict_bytes = 0usize;
    let mut has_staged = false;
    let mut has_modified = false;
    let mut has_untracked = false;
    let mut has_conflicts = false;

    for line in porcelain.lines() {
        if let Some(b) = line.strip_prefix("## ") {
            branch_len = b.len();
            continue;
        }
        if line.len() < 4 {
            continue;
        }
        let bytes = line.as_bytes();
        let x = bytes[0] as char;
        let y = bytes[1] as char;
        let path_len = line[3..].trim().len();

        if x == '?' && y == '?' {
            has_untracked = true;
            untracked_bytes += 2 + path_len;
        } else if x == 'U' || y == 'U' || (x == 'A' && y == 'A') || (x == 'D' && y == 'D') {
            has_conflicts = true;
            conflict_bytes += 18 + path_len;
        } else {
            if x != ' ' {
                has_staged = true;
                staged_bytes += 14 + path_len;
            }
            if y != ' ' {
                has_modified = true;
                modified_bytes += 14 + path_len;
            }
        }
    }

    let mut total = 12 + branch_len + 48; // "On branch <branch>\nYour branch is up to date...\n\n"
    if !has_staged && !has_modified && !has_untracked && !has_conflicts {
        total += 38; // "nothing to commit, working tree clean\n"
    } else {
        if has_conflicts {
            total += 68 + conflict_bytes;
        }
        if has_staged {
            total += 82 + staged_bytes;
        }
        if has_modified {
            total += 165 + modified_bytes;
        }
        if has_untracked {
            total += 88 + untracked_bytes;
        }
    }
    total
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
    let extra_args = &opts.args[1..];
    let mut cmd = Command::new("git");
    cmd.args(["log", "--oneline", "-n", "20"]).args(extra_args);

    let output = cmd
        .output()
        .map_err(|e| format!("failed to run git log: {e}"))?;
    if !output.stderr.is_empty() {
        let _ = io::stderr().write_all(&output.stderr);
    }
    let code = output.status.code().unwrap_or(1);
    crate::cli::hint_after_failure("git", &opts.args, code, &output.stderr);
    if code != 0 || output.stdout.is_empty() {
        return Ok(ExitCode::from(code as u8));
    }

    let out_bytes = output.stdout.len();
    crate::output::write(&output.stdout)?;

    if opts.log_stats {
        // Estimate verbose git log baseline (~3.5x oneline: commit hash + Author + Date + blank lines)
        let lines = raw_bytes_lines(&output.stdout);
        let est_raw = out_bytes + lines * 110;
        telemetry::log_cmd_event(
            "git",
            "git:log",
            telemetry::command_fingerprint("git", &opts.args),
            "git",
            "auto",
            "trimmed",
            lines,
            est_raw,
            out_bytes,
        );
    }

    Ok(ExitCode::SUCCESS)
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
