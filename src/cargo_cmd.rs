use std::collections::{BTreeMap, BTreeSet};
use std::process::{Command, ExitCode};

use crate::cli::ExecTrimOptions;
use crate::stream::{Filter, Keep};
use crate::wrap::{Mode, Tool, combine_streams};

/// The subcommands filtered as their output arrives, each stream on its own stream, so
/// with `2>&1` the lines keep the order cargo printed them in.
pub(crate) const STREAMED: &[&str] = &["test", "build", "check", "clippy", "b", "c"];

/// Whether `trm cargo` with these arguments filters the output.
pub(crate) fn filters(args: &[String]) -> bool {
    match args.first().map(String::as_str).unwrap_or("") {
        // A line a test prints cannot be told from one about the tests
        "test" => !shows_test_output(args),
        s if STREAMED.contains(&s) => true,
        "fmt" => args.iter().any(|arg| arg == "--check"),
        _ => false,
    }
}

pub fn run(opts: &ExecTrimOptions) -> Result<ExitCode, String> {
    let subcmd = opts.args.first().map(|s| s.as_str()).unwrap_or("");
    // Where both streams reach one reader, as in an agent's capture or after `2>&1`,
    // one pipe keeps the order cargo wrote them in
    let merged = STREAMED.contains(&subcmd) && crate::stream::same_destination();
    let mut command = Command::new("cargo");
    command.args(&opts.args);
    let tool = Tool {
        program: "cargo",
        command,
        opts,
        event: Some(("cargo", format!("cargo:{subcmd}"), "rust")),
    };
    if opts.raw || !filters(&opts.args) {
        return tool.passthrough();
    }
    if subcmd != "fmt" {
        let mut filter = CargoFilter::new(subcmd == "test");
        filter.merged = merged;
        return tool.stream(&mut filter);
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

/// Whether this is one of Cargo's progress lines exactly as Cargo prints them: its verb
/// right-aligned to 12 columns and followed by what Cargo writes after that verb, as in
/// `   Compiling demo v0.1.0 (/w)`.
fn is_status_line(line: &str) -> bool {
    let text = line.trim_start_matches(' ');
    let Some((verb, rest)) = text.split_once(' ') else {
        return false;
    };
    // `name v1.2.3`, then nothing or ` (…)`
    let versioned = || {
        let mut words = rest.splitn(3, ' ');
        let name = words.next().unwrap_or_default();
        let version = words.next().and_then(|v| v.strip_prefix('v'));
        !name.is_empty()
            && version.is_some_and(|v| v.starts_with(|c: char| c.is_ascii_digit()))
            && words.next().is_none_or(|more| more.starts_with('('))
    };
    // `serde v1.0.100 -> v1.0.200`, as a lockfile change, then nothing or ` (…)`
    let changed = || {
        let mut words = rest.splitn(5, ' ');
        let name = words.next().unwrap_or_default();
        let mut version = || words.next().and_then(|v| v.strip_prefix('v'));
        let numbered =
            |v: Option<&str>| v.is_some_and(|v| v.starts_with(|c: char| c.is_ascii_digit()));
        !name.is_empty()
            && numbered(version())
            && words.next() == Some("->")
            && numbered(words.next().and_then(|v| v.strip_prefix('v')))
            && words.next().is_none_or(|more| more.starts_with('('))
    };
    // `1 crate` or `3 crates`, then more
    let counted = || {
        rest.split_once(' ').is_some_and(|(n, more)| {
            n.parse::<usize>().is_ok()
                && (more.starts_with("crate ") || more.starts_with("crates "))
        })
    };
    line.len() - text.len() + verb.len() == 12
        && match verb {
            "Compiling" | "Checking" | "Fresh" | "Adding" | "Removing" | "Unchanged" => versioned(),
            "Downgrading" => changed(),
            // `serde v1.0.219`, or `3 crates (1.2 MB) in 0.52s`
            "Downloaded" => versioned() || counted(),
            // `` `dev` profile [unoptimized] target(s) in 0.4s``, before Cargo 1.77
            // `dev [unoptimized] target(s) in 0.4s`
            "Finished" => {
                rest.starts_with('`') && rest.contains("` profile [")
                    || rest.split_once(" [").is_some_and(|(profile, more)| {
                        !profile.is_empty()
                            && profile
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                            && more.contains("] target(s) in ")
                    })
            }
            "Running" => ["unittests ", "tests/", "benches/", "`"]
                .iter()
                .any(|p| rest.starts_with(p)),
            "Doc-tests" => !rest.is_empty() && !rest.contains(' '),
            "Updating" => {
                changed()
                    || rest.ends_with(" index")
                    || ["git repository `", "git submodule `"]
                        .iter()
                        .any(|p| rest.starts_with(p))
            }
            "Locking" => {
                rest.starts_with(|c: char| c.is_ascii_digit()) && rest.contains(" package")
            }
            "Downloading" => rest.starts_with("crates") || counted(),
            "Blocking" => rest.starts_with("waiting for file lock"),
            _ => false,
        }
}

/// Whether the tests print their own output as they run, where a line Cargo would
/// print can come from a test.
fn shows_test_output(args: &[String]) -> bool {
    args.iter()
        .any(|a| matches!(a.as_str(), "--nocapture" | "--no-capture" | "--show-output"))
        || std::env::var("RUST_TEST_NOCAPTURE").is_ok_and(|v| v != "0")
}

/// Hides Cargo's progress and, for `cargo test`, the lines of passing tests.
/// Anything unfamiliar is shown: it may be all a stalled run says.
#[derive(Default)]
struct CargoFilter {
    test: bool,
    /// Both streams come through one pipe
    merged: bool,
    failures: Option<Failures>,
    /// In a failing build script's output, which Cargo prints indented under
    /// `--- stdout` and `--- stderr`
    in_build_output: bool,
    saw_result: bool,
    counts: Counts,
    /// How many runs have begun without a result line so far: a test can start another run,
    /// and one that ends its whole program leaves none
    open: usize,
    /// The passed and ignored tests that libtest named, for the runs without a result
    named: Counts,
    /// How many tests were ignored for each reason given
    reasons: BTreeMap<String, usize>,
}

/// What a libtest summary counts.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Counts {
    passed: usize,
    failed: usize,
    ignored: usize,
    measured: usize,
    filtered: usize,
}

/// The part of libtest's output that starts with `failures:`: what each failing test
/// printed, under `---- name stdout ----`, then `failures:` again and their names. A test
/// can print the output of another run, so only the names tell where it ends.
#[derive(Default)]
struct Failures {
    /// The first test with a heading
    first: Option<String>,
    /// These lines are the names
    names: bool,
    /// The first test is among them
    complete: bool,
    /// The counts of the last result line that did not end this part
    result: Option<Counts>,
}

impl Failures {
    fn line(&mut self, line: &str) {
        let name = line.strip_prefix("    ");
        if line.trim() == "failures:" {
            self.names = true;
        } else if name.is_none() && !line.trim().is_empty() {
            self.names = false;
        }
        self.complete |= self.names && name.is_some() && name == self.first.as_deref();
        if self.first.is_none()
            && let Some(heading) = line.strip_prefix("---- ")
            && let Some(heading) = heading.trim_end().strip_suffix(" ----")
        {
            let test = heading.strip_suffix(" stdout").unwrap_or(heading);
            self.first = Some(test.to_string());
        }
    }

    /// Whether libtest's own result can come next
    fn end(&self) -> bool {
        self.first.is_none() || self.complete
    }
}

impl CargoFilter {
    fn count(&mut self, counts: Counts) {
        self.saw_result = true;
        // A run of no tests was not counted
        let any = counts.passed + counts.failed + counts.ignored + counts.measured > 0;
        self.open -= usize::from(any && self.open > 0);
        self.counts.passed += counts.passed;
        self.counts.failed += counts.failed;
        self.counts.ignored += counts.ignored;
        self.counts.measured += counts.measured;
        self.counts.filtered += counts.filtered;
    }

    /// `without a "test result" line: 2 passed; 1 ignored`, for the tests that were named and
    /// are in no total: their lines are hidden. Which run they are from is not known, as a
    /// test can start one that is cut off.
    fn without_result(&self) -> Option<String> {
        let counts: Vec<String> = [
            (self.named.passed, self.counts.passed, "passed"),
            (self.named.ignored, self.counts.ignored, "ignored"),
        ]
        .iter()
        .filter(|(named, told, _)| named > told)
        .map(|(named, told, what)| format!("{} {what}", named - told))
        .collect();
        if !counts.is_empty() {
            let counts = counts.join("; ");
            return Some(format!("  without a \"test result\" line: {counts}\n"));
        }
        let none = self.open > 0 && !self.saw_result;
        none.then(|| "  no \"test result\" line\n".to_string())
    }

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
        if stderr || self.merged {
            // Every line of a build script's output is its own, however it looks: a
            // script can print a line laid out as Cargo's status. It ends at Cargo's next
            // line that is not indented. With `--keep-going` there may be none, so the
            // crates built after a failing script are shown as well.
            if self.in_build_output && !line.is_empty() && !line.starts_with(' ') {
                self.in_build_output = false;
            }
            self.in_build_output |= matches!(trimmed, "--- stdout" | "--- stderr");
            if self.in_build_output {
                return Keep::Show;
            }
        }
        // Only a line laid out as Cargo's status is progress: a program a test or a build
        // runs can write to stderr too. From one pipe, a failing test's own lines stay.
        let status = is_status_line(line) && (stderr || self.merged && self.failures.is_none());
        if stderr || status {
            if crate::stream::diagnostic(line) {
                return Keep::Show;
            }
            // `Finished` ends a build's output, but `cargo test` goes on to its tests
            let finished = trimmed.starts_with("Finished ");
            return if status && (self.test || !finished) {
                Keep::Progress
            } else {
                Keep::Show
            };
        }
        if !self.test {
            return Keep::Show;
        }
        // Aggregate `test result: ok. 15 passed; 0 failed; 0 ignored; ...`. Another line
        // starting so, such as a failing test's own output, is shown
        let result = parse_test_result_counts(trimmed);
        if let Some(counts) = result
            && self.failures.as_ref().is_none_or(Failures::end)
        {
            self.failures = None;
            self.count(counts);
            return Keep::Progress;
        }
        if trimmed == "failures:" {
            self.failures.get_or_insert_default();
        }
        if let Some(failures) = &mut self.failures {
            failures.line(line);
            failures.result = result.or(failures.result);
            return Keep::Show;
        }
        let running = trimmed
            .strip_prefix("running ")
            .and_then(|rest| rest.strip_suffix(" tests").or(rest.strip_suffix(" test")));
        if let Some(tests) = running.and_then(|tests| tests.parse::<usize>().ok()) {
            self.open += usize::from(tests > 0);
            return Keep::Hide;
        }
        if trimmed.is_empty() {
            return Keep::Hide;
        }
        // Outside a run such lines are a program's own
        if self.open == 0 {
            return Keep::Show;
        }
        if let Some(reason) = ignore_reason(line) {
            *self.reasons.entry(reason.to_string()).or_default() += 1;
            self.named.ignored += 1;
            return Keep::Hide;
        }
        let test = trimmed.strip_prefix("test ");
        match test.and_then(|test| test.rsplit_once("... ")) {
            Some((_, "ok")) => {
                self.named.passed += 1;
                return Keep::Hide;
            }
            Some((_, "ignored")) => {
                self.named.ignored += 1;
                return Keep::Hide;
            }
            _ => {}
        }
        // `cargo test -q` marks each test with one character, then says how far it is:
        // `.i 2/9`. From one pipe, what Cargo prints after a run that was cut off stands in
        // the same line
        let after = trimmed.trim_start_matches(['.', 'i', 'F']);
        let marks = &trimmed[..trimmed.len() - after.len()];
        let progress = after.bytes().all(|b| b"/ 0123456789".contains(&b));
        if !marks.is_empty() && (progress || after.starts_with("error: ") || is_status_line(after))
        {
            self.named.passed += marks.matches('.').count();
            self.named.ignored += marks.matches('i').count();
            if progress && !marks.contains('F') {
                return Keep::Hide;
            }
        }
        Keep::Show
    }

    fn merged(&self) -> bool {
        self.merged
    }

    fn summary(&mut self, success: bool, _shown_stdout: bool) -> Option<String> {
        // Another test harness may not name the failing tests at the end
        if let Some(counts) = self.failures.take().and_then(|failures| failures.result) {
            self.count(counts);
        }
        let mut summary = String::new();
        if self.saw_result {
            let Counts {
                passed,
                failed,
                ignored,
                measured,
                filtered,
            } = self.counts;
            let status = if failed == 0 && success {
                "ok"
            } else {
                "FAILED"
            };
            summary = format!("test result: {status}. {passed} passed; {failed} failed");
            if ignored > 0 {
                summary.push_str(&format!("; {ignored} ignored"));
            }
            // The name given matched no test, which `0 passed` alone does not say. After a
            // failure it may have: a test that ends its whole binary leaves no count
            if success && passed + failed + ignored + measured == 0 && filtered > 0 {
                summary.push_str(&format!("; {filtered} filtered out"));
            }
            summary.push('\n');
        }
        summary.extend(self.without_result());
        for (reason, count) in &self.reasons {
            summary.push_str(&format!("  {count} ignored: {reason}\n"));
        }
        (!summary.is_empty()).then_some(summary)
    }
}

/// The reason in libtest's line for a test with `#[ignore = "reason"]`:
/// `test name ... ignored, reason`.
fn ignore_reason(line: &str) -> Option<&str> {
    let (_, reason) = line.strip_prefix("test ")?.split_once(" ... ignored, ")?;
    Some(reason.trim()).filter(|reason| !reason.is_empty())
}

/// The counts of a libtest summary: `test result: ok.` or `FAILED.`, then `N passed;
/// N failed`, then any of `N ignored`, `N measured`, `N filtered out` and
/// `finished in …s`, in that order. Any other line is not one.
fn parse_test_result_counts(line: &str) -> Option<Counts> {
    let rest = line.strip_prefix("test result: ")?;
    let rest = rest
        .strip_prefix("ok. ")
        .or_else(|| rest.strip_prefix("FAILED. "))?;
    let mut fields = rest.split("; ").peekable();
    let mut count = |name: &str| {
        let n = fields.peek()?.strip_suffix(name)?.parse::<usize>().ok()?;
        fields.next();
        Some(n)
    };
    let counts = Counts {
        passed: count(" passed")?,
        failed: count(" failed")?,
        ignored: count(" ignored").unwrap_or(0),
        measured: count(" measured").unwrap_or(0),
        filtered: count(" filtered out").unwrap_or(0),
    };
    let timed = |field: &str| {
        field
            .strip_prefix("finished in ")
            .and_then(|time| time.strip_suffix('s'))
            .is_some_and(|time| time.parse::<f64>().is_ok())
    };
    match (fields.next(), fields.next()) {
        (None, _) => Some(counts),
        (Some(field), None) if timed(field) => Some(counts),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::filtered;

    #[test]
    fn cargo_build_hides_progress_and_keeps_warnings() {
        // No `\` after the opening quote: it would also remove the alignment
        let raw = "   Compiling serde v1.0.0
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
    fn from_one_pipe_only_cargos_own_status_lines_are_progress() {
        let mut filter = CargoFilter::new(true);
        filter.merged = true;
        let pieces = [(
            false,
            "   Compiling demo v0.1.0 (/w)
warning: unused variable: `y`
Compiling is what this test prints
   Compiling payment details
    Finished `test` profile [unoptimized] target(s) in 0.5s
     Running unittests src/lib.rs (target/debug/deps/demo-1)
running 2 tests
test tests::passes ... ok
test tests::breaks ... FAILED

failures:

---- tests::breaks stdout ----
   Compiling a line this test prints
thread 'tests::breaks' panicked at src/lib.rs:4:9:

failures:
    tests::breaks

test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out
error: test failed, to rerun pass `--lib`
",
        )];
        assert_eq!(
            crate::stream::filtered(&mut filter, &pieces, false),
            "warning: unused variable: `y`
Compiling is what this test prints
   Compiling payment details
test tests::breaks ... FAILED
failures:

---- tests::breaks stdout ----
   Compiling a line this test prints
thread 'tests::breaks' panicked at src/lib.rs:4:9:

failures:
    tests::breaks

error: test failed, to rerun pass `--lib`
test result: FAILED. 1 passed; 1 failed
"
        );
    }

    #[test]
    fn only_cargos_own_progress_lines_count_as_status() {
        for line in [
            "   Compiling demo v0.1.0 (/w)",
            "   Compiling serde v1.0.219",
            "    Checking demo v0.1.0 (/w)",
            "    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.52s",
            "     Running unittests src/lib.rs (target/debug/deps/demo-1)",
            "     Running tests/cli.rs (target/debug/deps/cli-2)",
            "     Running `target/debug/demo`",
            "   Doc-tests demo",
            "    Updating crates.io index",
            "     Locking 2 packages to latest compatible versions",
            " Downloading crates ...",
            "  Downloaded serde v1.0.219",
            "    Blocking waiting for file lock on build directory",
            // Lockfile changes
            "    Updating serde v1.0.100 -> v1.0.200",
            " Downgrading serde v1.0.200 -> v1.0.100",
            "    Removing serde v1.0.100",
            "   Unchanged serde v1.0.100 (available: v1.0.200)",
            "      Adding serde v1.0.219 (available: v1.0.220)",
            // Cargo before 1.77
            "    Finished test [unoptimized + debuginfo] target(s) in 1.00s",
            "    Finished release [optimized] target(s) in 2.30s",
        ] {
            assert!(is_status_line(line), "{line:?}");
        }
        for line in [
            "   Compiling payment details",
            "   Compiling demo v0.1.0 and then some",
            "Compiling demo v0.1.0",
            "     Compiling demo v0.1.0",
            "    Finished the payment",
            "     Running the payment job",
            "   Doc-tests demo and more",
            "     Warning something",
            "    Updating serde from v1 to v2",
            "    Updating serde v1.0.100 -> soon",
            "    Finished the job [now] target(s) in 1s",
            "    Finished test [unoptimized]",
            "",
        ] {
            assert!(!is_status_line(line), "{line:?}");
        }
    }

    /// What Cargo prints when a build script fails: its own output, indented
    const BUILD_SCRIPT_FAILURE: &str = "   Compiling bs v0.1.0 (/w)
error: failed to run custom build command for `bs v0.1.0 (/w)`

Caused by:
  process didn't exit successfully: `/w/target/debug/build/bs-1/build-script-build` (exit status: 101)
  --- stdout
  Running `cc -c foo.c`
   Compiling demo v0.1.0 (/w)
  Downloaded libfoo v1.2.3

  --- stderr
  Checking for libfoo... not found
  Compiling native code failed
  Updating config
  Downloading crates ...
  no libfoo

  thread 'main' panicked at build.rs:8:5:
  missing libfoo
  note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace
warning: build failed, waiting for other jobs to finish...
   Compiling other v0.1.0 (/w/other)
";

    #[test]
    fn a_failing_build_script_shows_all_its_output() {
        let expected = BUILD_SCRIPT_FAILURE
            .strip_prefix("   Compiling bs v0.1.0 (/w)\n")
            .and_then(|rest| rest.strip_suffix("   Compiling other v0.1.0 (/w/other)\n"))
            .unwrap();
        for test in [false, true] {
            // On stderr, and from one pipe after `2>&1`
            for (merged, stderr) in [(false, true), (true, false)] {
                let mut filter = CargoFilter::new(test);
                filter.merged = merged;
                let pieces = [(stderr, BUILD_SCRIPT_FAILURE)];
                let out = filtered(&mut filter, &pieces, false);
                // From one pipe, `cargo test` hides blank lines outside a failure
                let expected = if test && merged {
                    expected.replacen("`\n\nCaused", "`\nCaused", 1)
                } else {
                    expected.to_string()
                };
                assert_eq!(out, expected, "test={test} merged={merged}");
            }
        }
    }

    #[test]
    fn a_build_script_block_shows_lines_laid_out_as_cargos_status() {
        // A script line can look just like Cargo's own; with `--keep-going` the crates
        // built after the script are shown too, since nothing tells them apart
        let raw = "  --- stderr
  Checking for libfoo... not found
   Compiling b v0.1.0 (/w/b)
warning: build failed, waiting for other jobs to finish...
   Compiling c v0.1.0 (/w/c)
";
        for (merged, stderr) in [(false, true), (true, false)] {
            let mut filter = CargoFilter::new(false);
            filter.merged = merged;
            assert_eq!(
                filtered(&mut filter, &[(stderr, raw)], false),
                "  --- stderr\n  Checking for libfoo... not found\n   Compiling b v0.1.0 (/w/b)\nwarning: build failed, waiting for other jobs to finish...\n",
                "merged={merged}"
            );
        }
    }

    #[test]
    fn only_lines_laid_out_as_cargos_status_are_progress_on_stderr() {
        // A test's child process writes to stderr itself, past the test harness
        let stderr = "   Compiling demo v0.1.0 (/w)
    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.42s
     Running tests/cli.rs (target/debug/deps/cli-2)
Compiling the template failed
Updating cache at /tmp/x
Checking permissions... denied
   Compiling payment details
    Updating git repository `https://example.com/dep`
  Downloaded 3 crates (1.2 MB) in 0.52s
";
        let out = filtered(&mut CargoFilter::new(true), &[(true, stderr)], true);
        assert_eq!(
            out,
            "Compiling the template failed
Updating cache at /tmp/x
Checking permissions... denied
   Compiling payment details
"
        );
    }

    #[test]
    fn only_libtest_summaries_end_a_failure_and_are_counted() {
        for (line, counts) in [
            (
                "test result: ok. 15 passed; 0 failed; 2 ignored; 3 measured; 4 filtered out; finished in 0.01s",
                Some([15, 0, 2, 3, 4]),
            ),
            (
                "test result: FAILED. 1 passed; 1 failed",
                Some([1, 1, 0, 0, 0]),
            ),
            (
                "test result: ok. 1 passed; 0 failed; 0 ignored",
                Some([1, 0, 0, 0, 0]),
            ),
            ("test result: bogus", None),
            ("test result: ok. many passed; 0 failed", None),
            ("test result: ok. 1 passed; 0 failed; and more", None),
            ("test result: ok. 1 passed", None),
        ] {
            let read = parse_test_result_counts(line)
                .map(|c| [c.passed, c.failed, c.ignored, c.measured, c.filtered]);
            assert_eq!(read, counts, "{line}");
        }
        // Inside a failure, a test's own lines stay, Cargo-shaped or not
        for merged in [false, true] {
            let mut filter = CargoFilter::new(true);
            filter.merged = merged;
            let pieces = [(
                false,
                "test tests::breaks ... FAILED

failures:

---- tests::breaks stdout ----
test result: bogus
   Compiling demo v0.1.0 (/w)
thread 'tests::breaks' panicked at src/lib.rs:4:9:

failures:
    tests::breaks

test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out
",
            )];
            let out = crate::stream::filtered(&mut filter, &pieces, false);
            let kept = "test result: bogus\n   Compiling demo v0.1.0 (/w)\nthread";
            assert!(out.contains(kept), "merged={merged}:\n{out}");
            assert!(
                out.ends_with("test result: FAILED. 0 passed; 1 failed\n"),
                "{out}"
            );
        }
    }

    #[test]
    fn cargo_test_aggregates_passing_and_keeps_failures() {
        let progress = "   Compiling trm v0.1.0
    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.42s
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
    fn a_name_that_matches_no_test_is_told() {
        let run = |results: &[&str]| {
            let raw: String = results
                .iter()
                .map(|counts| format!("running 0 tests\ntest result: ok. {counts}\n"))
                .collect();
            filtered(&mut CargoFilter::new(true), &[(false, &raw)], true)
        };
        let none = "0 passed; 0 failed; 0 ignored; 0 measured; 7 filtered out";
        assert_eq!(
            run(&[none, none]),
            "test result: ok. 0 passed; 0 failed; 14 filtered out\n"
        );
        // A test that aborts leaves only the counts of the other binaries
        let raw = format!("running 1 test\nrunning 0 tests\ntest result: ok. {none}\n");
        assert_eq!(
            filtered(&mut CargoFilter::new(true), &[(false, &raw)], false),
            "test result: FAILED. 0 passed; 0 failed\n"
        );
        // Not when a test matched, or there are none to filter
        for (results, want) in [
            (
                &[
                    none,
                    "1 passed; 0 failed; 0 ignored; 0 measured; 9 filtered out",
                ][..],
                "1 passed; 0 failed",
            ),
            (
                &[
                    none,
                    "0 passed; 0 failed; 1 ignored; 0 measured; 9 filtered out",
                ],
                "0 passed; 0 failed; 1 ignored",
            ),
            (
                &["0 passed; 0 failed; 0 ignored; 2 measured; 9 filtered out"],
                "0 passed; 0 failed",
            ),
            // Benchmarks ran in the first binary
            (
                &[
                    "0 passed; 0 failed; 0 ignored; 2 measured; 9 filtered out",
                    none,
                ],
                "0 passed; 0 failed",
            ),
            (
                &["0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"],
                "0 passed; 0 failed",
            ),
        ] {
            assert_eq!(run(results), format!("test result: ok. {want}\n"));
        }
    }

    #[test]
    fn ignored_tests_take_one_line_per_reason() {
        let raw = "\
running 7 tests
test tests::empty ... ignored,\x20
test tests::multi ... ignored, first line
second line
test tests::net1 ... ignored, needs network
test tests::net2 ... ignored, needs network
test tests::plain ... ignored
test tests::slow ... ignored, slow ... ignored, really
  test tests::indented ... ignored, not libtest's
testing x ... ignored, not libtest's
test tests::bad ... FAILED

failures:

---- tests::bad stdout ----
test x ... ignored, printed by a test

failures:
    tests::bad

test result: FAILED. 0 passed; 1 failed; 6 ignored; 0 measured; 0 filtered out
running 1 test
test far ... ignored, needs network
test result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out
";
        for merged in [false, true] {
            let mut filter = CargoFilter::new(true);
            filter.merged = merged;
            assert_eq!(
                filtered(&mut filter, &[(false, raw)], false),
                "\
test tests::empty ... ignored,\x20
second line
  test tests::indented ... ignored, not libtest's
testing x ... ignored, not libtest's
test tests::bad ... FAILED
failures:

---- tests::bad stdout ----
test x ... ignored, printed by a test

failures:
    tests::bad

test result: FAILED. 0 passed; 1 failed; 7 ignored
  1 ignored: first line
  3 ignored: needs network
  1 ignored: slow ... ignored, really
"
            );
        }
        // Tests that end before their result: what was hidden is still told
        let raw = "running 2 tests\ntest a ... ignored, needs network\n";
        assert_eq!(
            filtered(&mut CargoFilter::new(true), &[(false, raw)], false),
            "  without a \"test result\" line: 1 ignored\n  1 ignored: needs network\n"
        );
    }

    #[test]
    fn a_run_without_a_result_is_told_apart_from_the_total() {
        let done = "running 2 tests\ntest a ... ok\ntest b ... ok\n\ntest result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n";
        let cut = "running 4 tests\ntest c ... ok\ntest d ... FAILED\ntest e ... ignored\n";
        let total = "test result: FAILED. 2 passed; 0 failed\n";
        let line = "  without a \"test result\" line: 1 passed; 1 ignored\n";
        for (raw, expected) in [
            (format!("{done}{cut}"), format!("test d ... FAILED\n{total}{line}")),
            // As with `--no-fail-fast`
            (format!("{cut}{done}"), format!("test d ... FAILED\n{total}{line}")),
            (cut.to_string(), format!("test d ... FAILED\n{line}")),
            // A test that starts another run, which has its own result
            (
                format!("running 1 test\n{done}test z ... ok\ntest result: ok. 1 passed; 0 failed\n"),
                "test result: FAILED. 3 passed; 0 failed\n".to_string(),
            ),
            // `cargo test -q`
            (
                "running 90 tests\n....i 5/90\nm::x --- FAILED\n..\n".to_string(),
                "m::x --- FAILED\n  without a \"test result\" line: 6 passed; 1 ignored\n"
                    .to_string(),
            ),
            (
                format!("{cut}{cut}"),
                "test d ... FAILED\ntest d ... FAILED\n  without a \"test result\" line: 2 passed; 2 ignored\n"
                    .to_string(),
            ),
            (
                "running 3 tests\n..error: test failed, to rerun pass `--lib`\n".to_string(),
                "..error: test failed, to rerun pass `--lib`\n  without a \"test result\" line: 2 passed\n"
                    .to_string(),
            ),
            (
                "running 3 tests\n".to_string(),
                "  no \"test result\" line\n".to_string(),
            ),
            (
                "running 3 tests\n...     Running tests/b.rs (target/debug/deps/b-1)\n".to_string(),
                "...     Running tests/b.rs (target/debug/deps/b-1)\n  without a \"test result\" line: 3 passed\n"
                    .to_string(),
            ),
            // A program that a test starts can be cut off too
            (
                "running 2 tests\ntest a ... ok\nrunning 3 tests\ntest x ... ok\ntest b ... ok\ntest result: ok. 2 passed; 0 failed\n".to_string(),
                "test result: FAILED. 2 passed; 0 failed\n  without a \"test result\" line: 1 passed\n".to_string(),
            ),
            // The usual test of a program that ends itself: it starts its own binary again
            (
                "running 1 test\n\nrunning 1 test\ntest exits ... ok\n\ntest result: ok. 1 passed; 0 failed\n".to_string(),
                "test result: FAILED. 1 passed; 0 failed\n".to_string(),
            ),
            // The tests of a program with its own harness are hidden, so they are counted
            (
                "running 3 tests\ntest a ... ok\ntest b ... ok\ntest spec ... ok\n1 spec ok\n".to_string(),
                "1 spec ok\n  without a \"test result\" line: 3 passed\n".to_string(),
            ),
            // A result from a program that opened no run is not that of the one before
            (
                "running 3 tests\ntest a ... ok\ntest b ... ok\ntest x ... ok\ntest result: ok. 1 passed; 0 failed\n".to_string(),
                "test result: FAILED. 1 passed; 0 failed\n  without a \"test result\" line: 2 passed\n"
                    .to_string(),
            ),
            // With its own harness, a program can print anything
            (
                "test parse ... ok\n......\ntest x ... ignored, slow\n.E.\n".to_string(),
                "test parse ... ok\n......\ntest x ... ignored, slow\n.E.\n".to_string(),
            ),
            (
                "running 2 tests\n.E.\nid: 7\ntest odd ... name ... ok\n".to_string(),
                ".E.\nid: 7\n  without a \"test result\" line: 1 passed\n".to_string(),
            ),
            // The result of a run without tests ends no other
            (
                "running 2 tests\nrunning 0 tests\ntest result: ok. 0 passed; 0 failed\ntest a ... ok\n".to_string(),
                "test result: FAILED. 0 passed; 0 failed\n  without a \"test result\" line: 1 passed\n"
                    .to_string(),
            ),
            // `-q` before Rust named the failing tests there
            (
                "running 4 tests\n.F.\n".to_string(),
                ".F.\n  without a \"test result\" line: 2 passed\n".to_string(),
            ),
            // `--fail-fast`
            (
                "running 9 tests\ntest a ... ok\ntest d ... FAILED\ntest result: FAILED. 1 passed; 1 failed\n".to_string(),
                "test d ... FAILED\ntest result: FAILED. 1 passed; 1 failed\n".to_string(),
            ),
            // What a program says is no run
            (
                "running integration tests\nrunning 0 tests\n".to_string(),
                "running integration tests\n".to_string(),
            ),
        ] {
            let out = filtered(&mut CargoFilter::new(true), &[(false, &raw)], false);
            assert_eq!(out, expected, "{raw}");
        }
    }

    /// Every test is in the output, in the total or in the line about unfinished runs,
    /// however the runs follow one another and wherever one is cut off.
    #[test]
    fn no_test_is_left_out_of_the_counts() {
        let mut seed = 7u64;
        let mut random = |below: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % below
        };
        let number = |text: &str, after: &str| -> usize {
            let sum = |line: &str| {
                let before = line.split(after).next().filter(|b| b.len() < line.len());
                before.and_then(|b| b.rsplit(' ').next()?.parse::<usize>().ok())
            };
            text.lines().filter_map(sum).sum::<usize>()
        };
        for case in 0..2000 {
            let (mut raw, mut seen, mut failed) = (String::new(), [0usize; 3], 0);
            for _ in 0..random(4) {
                let mut own = [0usize; 3];
                let tests = random(6);
                raw.push_str(&format!("running {tests} tests\n"));
                let cut = random(4) == 0;
                for test in 0..tests.saturating_sub(u64::from(cut)) {
                    let verdict = random(6).saturating_sub(3) as usize;
                    own[verdict] += 1;
                    let word = ["ok", "FAILED", "ignored"][verdict];
                    raw.push_str(&format!("test t{test} ... {word}\n"));
                }
                if !cut {
                    let [passed, failed, ignored] = own;
                    let word = if failed > 0 { "FAILED" } else { "ok" };
                    raw.push_str(&format!("\ntest result: {word}. {passed} passed; {failed} failed; {ignored} ignored; 0 measured; 0 filtered out\n\n"));
                }
                (0..3).for_each(|i| seen[i] += own[i]);
                // Every failing test is in the output by name
                failed += own[1];
            }
            let out = filtered(&mut CargoFilter::new(true), &[(false, &raw)], false);
            assert_eq!(
                out.matches("... FAILED").count(),
                failed,
                "case {case}:\n{raw}"
            );
            let told = [" passed", " ignored"].map(|what| number(&out, what));
            assert_eq!(told, [seen[0], seen[2]], "case {case}:\n{raw}\n=>\n{out}");
        }
    }

    #[test]
    fn a_failing_test_can_print_the_output_of_another_run() {
        let inner = "\
running 2 tests
test c ... ignored, needs token
test d ... ok
test result: ok. 1 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out
running 1 test
test e ... FAILED

failures:

---- e stdout ----
no

failures:
    e

test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out
test f ... ok
";
        let raw = format!(
            "\
running 3 tests
test i ... ignored, needs network
test runs_inner ... FAILED
test z ... FAILED

failures:

---- runs_inner stdout ----
{inner}
---- z stdout ----
no

failures:
    runs_inner
    z

test result: FAILED. 0 passed; 2 failed; 1 ignored; 0 measured; 0 filtered out
running 1 test
test last ... ok
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
"
        );
        for merged in [false, true] {
            let mut filter = CargoFilter::new(true);
            filter.merged = merged;
            let out = filtered(&mut filter, &[(false, &raw)], false);
            assert!(out.contains(inner), "{out}");
            assert!(
                out.ends_with(
                    "    runs_inner
    z

test result: FAILED. 1 passed; 2 failed; 1 ignored
  1 ignored: needs network
"
                ),
                "{out}"
            );
        }
        // A heading a passing test's child process prints opens no section
        let raw =
            "running 1 test\nfailures:\nnone\ntest a ... ok\ntest result: ok. 1 passed; 0 failed\n";
        assert_eq!(
            filtered(&mut CargoFilter::new(true), &[(false, raw)], true),
            "failures:\nnone\ntest a ... ok\ntest result: ok. 1 passed; 0 failed\n"
        );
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
