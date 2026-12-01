use std::collections::BTreeSet;
use std::process::{Command, ExitCode};

use crate::cli::ExecTrimOptions;
use crate::stream::{Filter, Keep};
use crate::wrap::{Mode, Tool, combine_streams};

pub fn run(opts: &ExecTrimOptions) -> Result<ExitCode, String> {
    let subcmd = opts.args.first().map(|s| s.as_str()).unwrap_or("");
    let trims = match subcmd {
        "test" | "build" | "check" | "clippy" | "b" | "c" => true,
        "fmt" => opts.args.iter().any(|arg| arg == "--check"),
        _ => false,
    };
    let mut command = Command::new("cargo");
    command.args(&opts.args);
    let tool = Tool {
        program: "cargo",
        command,
        opts,
        event: Some(("cargo", format!("cargo:{subcmd}"), "rust")),
    };
    if opts.raw || !trims {
        return tool.passthrough();
    }
    if subcmd != "fmt" {
        return tool.stream(&mut CargoFilter::new(subcmd == "test"));
    }
    // Shortening whole diffs needs the complete output
    tool.run(Mode::Merged, |output, _| {
        let stdout = trim_cargo_fmt(&String::from_utf8_lossy(&output.stdout));
        Some(combine_streams(stdout.as_bytes(), &output.stderr))
    })
}

fn trim_cargo_fmt(raw: &str) -> String {
    let mut files = BTreeSet::new();
    let mut summary = String::new();
    let mut in_diff = false;
    for line in raw.split_inclusive('\n') {
        if let Some((path, number)) = line
            .trim_end_matches(['\r', '\n'])
            .strip_prefix("Diff in ")
            .and_then(|header| header.strip_suffix(':'))
            .and_then(|header| header.rsplit_once(':'))
            && !path.is_empty()
            && number.parse::<usize>().is_ok()
        {
            if files.insert(path) {
                summary.push_str(line);
            }
            in_diff = true;
            continue;
        }

        // Rustfmt can color additions and removals, resetting before the next line.
        let body = line
            .trim_start_matches("\x1b(B\x1b[m")
            .trim_start_matches("\x1b[0m");
        if in_diff
            && (body.starts_with([' ', '+', '-'])
                || body.starts_with("\x1b[31m-")
                || body.starts_with("\x1b[32m+"))
        {
            continue;
        }
        in_diff = false;
        summary.push_str(line);
    }
    if !files.is_empty() {
        if !summary.ends_with('\n') {
            summary.push('\n');
        }
        summary.push_str(&format!(
            "Files needing formatting: {} (use --raw for full diffs)\n",
            files.len()
        ));
    }
    summary
}

fn is_cargo_progress(trimmed: &str) -> bool {
    trimmed.starts_with("Compiling ")
        || trimmed.starts_with("Checking ")
        || trimmed.starts_with("Downloading ")
        || trimmed.starts_with("Downloaded ")
        || trimmed.starts_with("Updating ")
        || trimmed.starts_with("Locking ")
        || trimmed.starts_with("Adding ")
        || trimmed.starts_with("Fresh ")
        || trimmed.starts_with("Blocking waiting for file lock")
        || trimmed.starts_with("Running unittests ")
        || trimmed.starts_with("Running tests/")
        || trimmed.starts_with("Running `")
        || trimmed.starts_with("Doc-tests ")
}

/// Hides Cargo's progress and, for `cargo test`, the lines of passing tests.
/// Anything unfamiliar is shown: it may be all a stalled run says.
#[derive(Default)]
struct CargoFilter {
    test: bool,
    in_failures: bool,
    saw_result: bool,
    passed: usize,
    failed: usize,
    ignored: usize,
}

impl CargoFilter {
    fn new(test: bool) -> Self {
        Self {
            test,
            ..Self::default()
        }
    }
}

impl Filter for CargoFilter {
    fn line(&mut self, stderr: bool, line: &str) -> Keep {
        let trimmed = line.trim();
        if stderr {
            // Cargo reports progress on stderr only
            let finished = self.test && trimmed.starts_with("Finished ");
            return if is_cargo_progress(trimmed) || finished {
                Keep::Progress
            } else {
                Keep::Show
            };
        }
        if !self.test {
            return Keep::Show;
        }
        // Aggregate `test result: ok. 15 passed; 0 failed; 0 ignored; ...`
        if trimmed.starts_with("test result:") {
            self.saw_result = true;
            self.in_failures = false;
            if let Some((p, f, ig)) = parse_test_result_counts(trimmed) {
                self.passed += p;
                self.failed += f;
                self.ignored += ig;
            }
            return Keep::Progress;
        }
        self.in_failures |= trimmed == "failures:";
        if self.in_failures {
            return Keep::Show;
        }
        let counting = trimmed.starts_with("running ")
            && (trimmed.ends_with(" tests") || trimmed.ends_with(" test"));
        let passing = trimmed.starts_with("test ")
            && (trimmed.ends_with("... ok") || trimmed.ends_with("... ignored"));
        // `cargo test -q` marks each passing or ignored test with one character
        let dots = trimmed.starts_with(['.', 'i'])
            && trimmed.bytes().all(|b| b"./i 0123456789".contains(&b));
        if trimmed.is_empty() || counting || passing || dots {
            Keep::Hide
        } else {
            Keep::Show
        }
    }

    fn summary(&mut self, success: bool, _shown_stdout: bool) -> Option<String> {
        if !self.saw_result {
            return None;
        }
        let status = if self.failed == 0 && success {
            "ok"
        } else {
            "FAILED"
        };
        let mut summary = format!(
            "test result: {status}. {} passed; {} failed",
            self.passed, self.failed
        );
        if self.ignored > 0 {
            summary.push_str(&format!("; {} ignored", self.ignored));
        }
        summary.push('\n');
        Some(summary)
    }
}

fn parse_test_result_counts(line: &str) -> Option<(usize, usize, usize)> {
    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut ignored = 0usize;
    for part in line.split(';') {
        let tokens: Vec<&str> = part.split_whitespace().collect();
        for w in tokens.windows(2) {
            if let Ok(n) = w[0].parse::<usize>() {
                match w[1].trim_end_matches('.') {
                    "passed" => passed = n,
                    "failed" => failed = n,
                    "ignored" => ignored = n,
                    _ => {}
                }
            }
        }
    }
    Some((passed, failed, ignored))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::filtered;

    #[test]
    fn cargo_build_hides_progress_and_keeps_warnings() {
        let raw = "\
   Compiling serde v1.0.0
   Checking trm v0.1.0 (/tmp/trm)
warning: unused variable: `x`
 --> src/main.rs:10:9
  |
10|     let x = 1;
  |         ^
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.42s
";
        let out = filtered(&mut CargoFilter::new(false), &[(true, raw)], true);
        assert!(!out.contains("Compiling serde"));
        assert!(!out.contains("Checking trm"));
        assert!(out.contains("warning: unused variable"));
        assert!(out.contains("Finished `dev` profile"));
    }

    #[test]
    fn cargo_test_aggregates_passing_and_keeps_failures() {
        let progress = "\
   Compiling trm v0.1.0
    Finished `test` profile
     Running unittests src/main.rs
";
        let passing = "\
running 2 tests
test a ... ok
test b ... ignored
test result: ok. 1 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out
running 2 tests
..
test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
";
        let pieces = [(true, progress), (false, passing)];
        assert_eq!(
            filtered(&mut CargoFilter::new(true), &pieces, true),
            "test result: ok. 3 passed; 0 failed; 1 ignored\n"
        );

        let failing = "\
running 2 tests
test a ... ok
printed by a test
test b ... FAILED

failures:

---- b stdout ----
thread 'b' panicked at 'boom'

failures:
    b

test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out
";
        let out = filtered(&mut CargoFilter::new(true), &[(false, failing)], false);
        assert!(!out.contains("test a ... ok"));
        assert!(out.contains("printed by a test"));
        assert!(out.contains("test b ... FAILED"));
        assert!(out.contains("panicked at 'boom'"));
        assert!(out.contains("test result: FAILED. 1 passed; 1 failed\n"));
    }

    #[test]
    fn cargo_fmt_summarizes_each_file_once_and_keeps_other_output() {
        let raw = concat!(
            "Diff in src/a.rs:1:\n-old\n+new\n",
            "Diff in src/a.rs:40:\n\x1b[31m-old\n\x1b(B\x1b[m\x1b[32m+new\n\x1b(B\x1b[m context\n",
            "Diff in src/b.rs:2:\n-old\n+new\n",
            "error: failed to resolve a different module\n  --> src/lib.rs:3:1\n",
        );
        assert_eq!(
            super::trim_cargo_fmt(raw),
            concat!(
                "Diff in src/a.rs:1:\nDiff in src/b.rs:2:\n",
                "error: failed to resolve a different module\n  --> src/lib.rs:3:1\n",
                "Files needing formatting: 2 (use --raw for full diffs)\n",
            )
        );
        assert_eq!(
            super::trim_cargo_fmt("warning: bad config\n"),
            "warning: bad config\n"
        );
    }
}
