use std::borrow::Cow;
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
    /// The runs that have begun and have no result line so far: a test can start another
    /// run, and one that ends its whole program leaves none
    open: Vec<Run>,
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

impl Counts {
    /// The tests of the run: `running N tests` said how many.
    fn tests(&self) -> usize {
        self.passed + self.failed + self.ignored + self.measured
    }
}

/// A run that `running N tests` began.
#[derive(Default)]
struct Run {
    tests: usize,
    /// The passed and ignored tests whose lines are hidden
    passed: usize,
    ignored: usize,
    /// Results of another number of tests: a test can print one, and another harness can
    /// count differently. They are shown, and count only if the run gets none of its own
    others: Vec<Counts>,
    /// Cargo has gone on to another program: what follows is not from this run
    past: bool,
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
        self.counts.passed += counts.passed;
        self.counts.failed += counts.failed;
        self.counts.ignored += counts.ignored;
        self.counts.measured += counts.measured;
        self.counts.filtered += counts.filtered;
    }

    /// Takes a result line. `false` if it is not known to be that of a run.
    fn result(&mut self, counts: Counts) -> bool {
        let tests = counts.tests();
        let last = |past: bool| {
            let same = |run: &Run| run.tests == tests && run.past == past;
            self.open.iter().rposition(same)
        };
        // A test that runs Cargo prints the start of other programs too, so a run can end
        // after them
        if let Some(at) = last(false).or_else(|| last(true)) {
            let run = self.open.remove(at);
            // Its tests that end after a run they started was cut off were taken for those
            // of that run
            let mut passed = counts.passed.saturating_sub(run.passed);
            let mut ignored = counts.ignored.saturating_sub(run.ignored);
            for inner in &mut self.open[at..] {
                let own = (passed.min(inner.passed), ignored.min(inner.ignored));
                (passed, ignored) = (passed - own.0, ignored - own.1);
                (inner.passed, inner.ignored) = (inner.passed - own.0, inner.ignored - own.1);
            }
        } else if tests > 0
            && let Some(run) = self.open.iter_mut().rfind(|run| !run.past)
        {
            run.others.push(counts);
            return false;
        }
        self.count(counts);
        true
    }

    /// Counts hidden tests for the run they are from. `false` if there is none they can be
    /// from: a program printed the line itself.
    fn named(&mut self, passed: usize, ignored: usize) -> bool {
        let room =
            |run: &&mut Run| !run.past && run.passed + run.ignored + passed + ignored <= run.tests;
        let run = self.open.iter_mut().rfind(room);
        run.map(|run| {
            run.passed += passed;
            run.ignored += ignored;
        })
        .is_some()
    }

    /// `a run of 4 tests has no "test result" line: 2 passed; 1 ignored`, for the runs that
    /// were cut off: the lines of those tests are hidden.
    fn without_result(&mut self) -> Option<String> {
        let mut cut = Vec::new();
        for run in std::mem::take(&mut self.open) {
            let own = |c: &Counts| c.passed >= run.passed && c.ignored >= run.ignored;
            if run.tests > 0 && !run.others.iter().any(own) {
                cut.push((run.tests, run.passed, run.ignored));
            }
            run.others.iter().for_each(|&counts| self.count(counts));
        }
        let (tests, passed, ignored) = cut.iter().fold((0, 0, 0), |sum, run| {
            (sum.0 + run.0, sum.1 + run.1, sum.2 + run.2)
        });
        let plural = if tests == 1 { "" } else { "s" };
        let mut line = match cut.len() {
            0 => return None,
            1 => format!("  a run of {tests} test{plural} has no \"test result\" line"),
            runs => format!("  {runs} runs with {tests} tests have no \"test result\" line"),
        };
        let counts: Vec<String> = [(passed, "passed"), (ignored, "ignored")]
            .iter()
            .filter(|(count, _)| *count > 0)
            .map(|(count, what)| format!("{count} {what}"))
            .collect();
        if !counts.is_empty() {
            line.push_str(&format!(": {}", counts.join("; ")));
        }
        line.push('\n');
        Some(line)
    }

    /// Cargo's line for the next program it runs ends the runs of the one before. Only from
    /// one pipe is the order of the two streams known.
    fn next_program(&mut self, status: &str) {
        let status = status.trim_start();
        if self.merged && (status.starts_with("Running ") || status.starts_with("Doc-tests ")) {
            self.open.iter_mut().for_each(|run| run.past = true);
        }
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
        let raw = line;
        let line = &*uncolored(raw);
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
            if status {
                self.next_program(line);
            }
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
            let known = self.result(counts);
            return if known { Keep::Progress } else { Keep::Show };
        }
        let running = trimmed
            .strip_prefix("running ")
            .and_then(|rest| rest.strip_suffix(" tests").or(rest.strip_suffix(" test")))
            .and_then(|tests| tests.parse::<usize>().ok());
        // Also after a `failures:` that a program printed before it was cut off
        if let Some(tests) = running
            && self.failures.as_ref().is_none_or(Failures::end)
        {
            self.open.push(Run {
                tests,
                ..Run::default()
            });
        }
        if trimmed == "failures:" {
            self.failures.get_or_insert_default();
        }
        if let Some(failures) = &mut self.failures {
            failures.line(line);
            failures.result = result.or(failures.result);
            return Keep::Show;
        }
        if running.is_some() {
            return Keep::Hide;
        }
        if trimmed.is_empty() {
            return Keep::Hide;
        }
        // libtest colors the verdict of a test, never its name
        let colored = |line: &str| {
            line.split("... ")
                .next()
                .is_some_and(|n| n.contains('\x1b'))
        };
        if let Some(test) = trimmed.strip_prefix("test ")
            && !colored(raw)
        {
            let reason = ignore_reason(line);
            let hidden = match test.rsplit_once("... ") {
                _ if reason.is_some() => self.named(0, 1),
                Some((_, "ok")) => self.named(1, 0),
                Some((_, "ignored")) => self.named(0, 1),
                _ => false,
            };
            if hidden {
                if let Some(reason) = reason {
                    *self.reasons.entry(reason.to_string()).or_default() += 1;
                }
                return Keep::Hide;
            }
        }
        // `cargo test -q` marks each test with one character, then says how far it is:
        // `.i 2/9`. From one pipe, what Cargo prints after a run that was cut off stands in
        // the same line
        let after = trimmed.trim_start_matches(['.', 'i', 'F']);
        let marks = &trimmed[..trimmed.len() - after.len()];
        let progress = after.bytes().all(|b| b"/ 0123456789".contains(&b));
        if !marks.is_empty() && (progress || after.starts_with("error: ") || is_status_line(after))
        {
            let own = self.named(marks.matches('.').count(), marks.matches('i').count());
            if own && progress && !marks.contains('F') {
                return Keep::Hide;
            }
            if is_status_line(after) {
                self.next_program(after);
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
            self.result(counts);
        }
        let without_result = self.without_result();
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
        summary.extend(without_result);
        for (reason, count) in &self.reasons {
            summary.push_str(&format!("  {count} ignored: {reason}\n"));
        }
        (!summary.is_empty()).then_some(summary)
    }
}

/// The line without the codes that color it, as with `--color=always`: `ESC[…m`, and the
/// `ESC(B` that some terminals need as well.
fn uncolored(line: &str) -> Cow<'_, str> {
    if !line.contains('\x1b') {
        return Cow::Borrowed(line);
    }
    let mut pieces = line.split('\x1b');
    let mut plain = pieces.next().unwrap_or_default().to_string();
    for piece in pieces {
        let code = |piece: &str| {
            let end = piece
                .strip_prefix('[')?
                .find(|c: char| !matches!(c, '0'..='9' | ';'))?
                + 1;
            piece[end..].starts_with('m').then_some(end + 1)
        };
        match code(piece).or(piece.starts_with("(B").then_some(2)) {
            Some(end) => plain.push_str(&piece[end..]),
            None => {
                plain.push('\x1b');
                plain.push_str(piece);
            }
        }
    }
    Cow::Owned(plain)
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
                .map(|counts| {
                    let tests = parse_test_result_counts(&format!("test result: ok. {counts}"));
                    let tests = tests.unwrap().tests();
                    format!("running {tests} tests\ntest result: ok. {counts}\n")
                })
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
            "test result: FAILED. 0 passed; 0 failed\n  a run of 1 test has no \"test result\" line\n"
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
            "  a run of 2 tests has no \"test result\" line: 1 ignored\n  1 ignored: needs network\n"
        );
    }

    /// The end of the line about runs without a result.
    fn no_result(runs: &str, counts: &str) -> String {
        let has = if runs.starts_with('a') { "has" } else { "have" };
        format!("  {runs} {has} no \"test result\" line{counts}\n")
    }

    #[test]
    fn a_run_without_a_result_is_told_apart_from_the_total() {
        let done = "running 2 tests\ntest a ... ok\ntest b ... ok\n\ntest result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n";
        let cut = "running 4 tests\ntest c ... ok\ntest d ... FAILED\ntest e ... ignored\n";
        let total = "test result: FAILED. 2 passed; 0 failed\n";
        let line = &no_result("a run of 4 tests", ": 1 passed; 1 ignored");
        let none = "running 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n";
        let failed = |passed: usize| format!("test result: FAILED. {passed} passed; 0 failed\n");
        for (raw, expected) in [
            (format!("{done}{cut}"), format!("test d ... FAILED\n{total}{line}")),
            // As with `--no-fail-fast`
            (format!("{cut}{done}"), format!("test d ... FAILED\n{total}{line}")),
            (cut.to_string(), format!("test d ... FAILED\n{line}")),
            // A test that starts another run, which has its own result
            (
                format!("running 1 test\n{done}test z ... ok\ntest result: ok. 1 passed; 0 failed\n"),
                failed(3),
            ),
            // `cargo test -q`
            (
                "running 90 tests\n....i 5/90\nm::x --- FAILED\n..\n".to_string(),
                format!(
                    "m::x --- FAILED\n{}",
                    no_result("a run of 90 tests", ": 6 passed; 1 ignored")
                ),
            ),
            (
                format!("{cut}{cut}"),
                format!(
                    "test d ... FAILED\ntest d ... FAILED\n{}",
                    no_result("2 runs with 8 tests", ": 2 passed; 2 ignored")
                ),
            ),
            (
                "running 3 tests\n..error: test failed, to rerun pass `--lib`\n".to_string(),
                format!(
                    "..error: test failed, to rerun pass `--lib`\n{}",
                    no_result("a run of 3 tests", ": 2 passed")
                ),
            ),
            // It ended before any test did, as with `exit(0)`: no other line says so
            (
                "running 3 tests\n".to_string(),
                no_result("a run of 3 tests", ""),
            ),
            (
                format!("running 3 tests\n{none}"),
                failed(0) + &no_result("a run of 3 tests", ""),
            ),
            (
                format!("{done}running 1 test\n{done}{none}"),
                failed(4) + &no_result("a run of 1 test", ""),
            ),
            (
                "running 3 tests\n...     Running tests/b.rs (target/debug/deps/b-1)\n".to_string(),
                format!(
                    "...     Running tests/b.rs (target/debug/deps/b-1)\n{}",
                    no_result("a run of 3 tests", ": 3 passed")
                ),
            ),
            // A program that a test starts can be cut off too
            (
                "running 2 tests\ntest a ... ok\nrunning 3 tests\ntest x ... ok\ntest b ... ok\ntest result: ok. 2 passed; 0 failed\n".to_string(),
                failed(2) + &no_result("a run of 3 tests", ": 1 passed"),
            ),
            (
                "running 2 tests\ntest a ... ok\nrunning 3 tests\ntest x ... ignored\ntest b ... ignored\ntest result: ok. 1 passed; 0 failed; 1 ignored\n".to_string(),
                "test result: FAILED. 1 passed; 0 failed; 1 ignored\n".to_string()
                    + &no_result("a run of 3 tests", ": 1 ignored"),
            ),
            // A test that starts its own binary again to see it end: one of the two runs has
            // no result
            (
                "running 1 test\n\nrunning 1 test\ntest exits ... ok\n\ntest result: ok. 1 passed; 0 failed\n".to_string(),
                failed(1) + &no_result("a run of 1 test", ""),
            ),
            // The tests of a program with its own harness are hidden, so they are counted
            (
                "running 3 tests\ntest a ... ok\ntest b ... ok\ntest spec ... ok\n1 spec ok\n".to_string(),
                format!("1 spec ok\n{}", no_result("a run of 3 tests", ": 3 passed")),
            ),
            // A result of too few tests is not that of the run
            (
                "running 3 tests\ntest a ... ok\ntest b ... ok\ntest x ... ok\ntest result: ok. 1 passed; 0 failed\n".to_string(),
                format!(
                    "test result: ok. 1 passed; 0 failed\n{}{}",
                    failed(1),
                    no_result("a run of 3 tests", ": 3 passed")
                ),
            ),
            // With its own harness, a program can print anything
            (
                "test parse ... ok\n......\ntest x ... ignored, slow\n.E.\n".to_string(),
                "test parse ... ok\n......\ntest x ... ignored, slow\n.E.\n".to_string(),
            ),
            (
                "running 2 tests\n.E.\nid: 7\ntest odd ... name ... ok\n".to_string(),
                format!(".E.\nid: 7\n{}", no_result("a run of 2 tests", ": 1 passed")),
            ),
            // More tests than the run has are not its own
            (
                "running 2 tests\ntest a ... ok\n...\ntest b ... ignored, slow\ntest c ... ok\n".to_string(),
                format!(
                    "...\ntest c ... ok\n{}  1 ignored: slow\n",
                    no_result("a run of 2 tests", ": 1 passed; 1 ignored")
                ),
            ),
            // The result of a run without tests ends no other
            (
                format!("running 2 tests\n{none}test a ... ok\n"),
                failed(0) + &no_result("a run of 2 tests", ": 1 passed"),
            ),
            // `-q` before Rust named the failing tests there
            (
                "running 4 tests\n.F.\n".to_string(),
                format!(".F.\n{}", no_result("a run of 4 tests", ": 2 passed")),
            ),
            // `--fail-fast`
            (
                "running 9 tests\ntest a ... ok\ntest d ... FAILED\ntest result: FAILED. 1 passed; 1 failed\n".to_string(),
                "test d ... FAILED\ntest result: FAILED. 1 passed; 1 failed\ntest result: FAILED. 1 passed; 1 failed\n".to_string(),
            ),
            // What a program says is no run
            (
                "running integration tests\nrunning 0 tests\n".to_string(),
                "running integration tests\n".to_string(),
            ),
            // A program that was cut off after its own `failures:`
            (
                format!("running 1 test\nfailures:\nrunning 2 tests\ntest result: ok. 2 passed; 0 failed\n{done}"),
                format!(
                    "failures:\nrunning 2 tests\n{}{}",
                    failed(4),
                    no_result("a run of 1 test", "")
                ),
            ),
        ] {
            let out = filtered(&mut CargoFilter::new(true), &[(false, &raw)], false);
            assert_eq!(out, expected, "{raw}");
        }
    }

    /// Each run is told by its own number of tests, so nothing that a run prints or leaves
    /// out changes what is said about it or another one.
    #[test]
    fn what_tests_print_makes_no_run_look_cut_off() {
        let ok = |n: usize| {
            format!(
                "\ntest result: ok. {n} passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n\n"
            )
        };
        let passed = |n: usize| format!("test result: ok. {n} passed; 0 failed\n");
        let ui = "test ui/a.rs ... ok\ntest ui/b.rs ... ok\ntest ui/c.rs ... ok\n";
        let two = "test a ... ok\ntest b ... ok\n";
        for (raw, expected) in [
            // As a test of macros prints, which compiles files; more than the run has are shown
            (
                format!("running 2 tests\n{ui}{two}{}", ok(2)),
                format!("test ui/c.rs ... ok\n{two}{}", passed(2)),
            ),
            (format!("running 9 tests\n{ui}{two}{}", ok(9)), passed(9)),
            (
                format!("running 2 tests\n...\n{two}{}", ok(2)),
                format!("...\n{}", passed(2)),
            ),
            // A line that a test prints like a result is not in the total
            (
                format!(
                    "running 2 tests\ntest result: ok. 7 passed; 0 failed\n{two}{}",
                    ok(2)
                ),
                format!("test result: ok. 7 passed; 0 failed\n{}", passed(2)),
            ),
            // Tests that libtest names after other text are missing from no other run
            (
                format!(
                    "running 2 tests\nlogtest a ... ok\nlogtest b ... ok\n{}running 3 tests\n{two}",
                    ok(2)
                ),
                format!(
                    "logtest a ... ok\nlogtest b ... ok\n{}{}",
                    passed(2),
                    no_result("a run of 3 tests", ": 2 passed")
                ),
            ),
            (
                format!(
                    "running 300 tests\n{}running 3 tests\n{two}{}",
                    ok(300),
                    ok(4)
                ),
                format!(
                    "{}{}",
                    ok(4).trim_start().trim_end().to_string() + "\n",
                    passed(304)
                ),
            ),
            // `--color=always`
            (
                format!("running 2 tests\n{two}{}", ok(2)).replace("ok", "\x1b[32mok\x1b(B\x1b[m"),
                passed(2),
            ),
            // Only the verdict is libtest's to color
            (
                format!(
                    "running 2 tests\ntest \x1b[0m\x1b[1mui/a.rs\x1b[0m ... \x1b[32mok\x1b[0m\n{two}{}",
                    ok(2)
                ),
                format!(
                    "test \x1b[0m\x1b[1mui/a.rs\x1b[0m ... \x1b[32mok\x1b[0m\n{}",
                    passed(2)
                ),
            ),
        ] {
            let out = filtered(&mut CargoFilter::new(true), &[(false, &raw)], true);
            assert_eq!(out, expected, "{raw}");
        }
    }

    #[test]
    fn from_one_pipe_the_next_program_ends_the_runs_of_the_one_before() {
        let run = |raw: &str| {
            let mut filter = CargoFilter::new(true);
            filter.merged = true;
            filtered(&mut filter, &[(false, raw)], true)
        };
        let next = "     Running tests/h.rs (target/debug/deps/h-1)\n";
        let own = "test parse ... ok\n......\ntest x ... ignored, slow\n";
        let total = "test result: ok. 3 passed; 0 failed\n";
        for (cut, line) in [
            ("running 9 tests\ntest a ... ok\n", ": 1 passed"),
            ("running 9 tests\n", ""),
        ] {
            for next in [next, "   Doc-tests demo\n"] {
                assert_eq!(
                    run(&format!("{cut}{next}{own}")),
                    format!("{own}{}", no_result("a run of 9 tests", line))
                );
                // Another harness can print a result and no `running` line
                assert_eq!(
                    run(&format!("{cut}{next}{own}{total}")),
                    format!("{own}{total}{}", no_result("a run of 9 tests", line))
                );
            }
        }
        // From two pipes the order of the lines is not known
        let pieces = [
            (false, "running 2 tests\ntest a ... ok\n"),
            (true, next),
            (
                false,
                "test b ... ok\ntest result: ok. 2 passed; 0 failed\n",
            ),
        ];
        assert_eq!(
            filtered(&mut CargoFilter::new(true), &pieces, true),
            "test result: ok. 2 passed; 0 failed\n"
        );
        // With `-q` tests have marks, and the next line follows them
        assert_eq!(
            run(&format!("running 9 tests\n..{next}{own}")),
            format!(
                "..{next}{own}{}",
                no_result("a run of 9 tests", ": 2 passed")
            )
        );
        // A test can run Cargo itself, and its own run goes on after that
        let inner =
            "running 2 tests\ntest x ... ok\ntest y ... ok\ntest result: ok. 2 passed; 0 failed\n";
        assert_eq!(
            run(&format!(
                "running 1 test\n{next}{inner}test a ... ok\ntest result: ok. 1 passed; 0 failed\n"
            )),
            format!("test a ... ok\n{total}")
        );
    }

    #[test]
    fn only_the_codes_for_color_are_removed() {
        for (line, plain) in [
            ("\x1b[1m\x1b[32mok\x1b(B\x1b[m.", "ok."),
            ("\x1b[38;5;9mé\x1b[0m", "é"),
            ("\x1b[2Kx\x1b", "\x1b[2Kx\x1b"),
            ("\x1b[31", "\x1b[31"),
            ("a", "a"),
        ] {
            assert_eq!(uncolored(line), plain, "{line:?}");
        }
    }

    /// The runs of a random output, as they were written.
    #[derive(Default)]
    struct Made {
        raw: String,
        /// The tests in results: passed and ignored
        total: [usize; 2],
        /// The runs without a result: how many, their tests, and those passed and ignored
        cut: [usize; 4],
        /// A run was cut off inside one of as many tests, so whose lines are whose is unknown
        alike: bool,
    }

    /// Adds a run of up to five tests, which can start others. With `noise`, tests print
    /// lines like those of libtest, and some runs do not name their tests.
    fn add_run(random: &mut dyn FnMut(u64) -> u64, made: &mut Made, around: &[usize], noise: bool) {
        let tests = random(6) as usize;
        let ends = tests == 0 || random(4) > 0;
        let named = !noise || !ends || random(3) > 0;
        let done = if ends {
            tests
        } else {
            random(tests as u64) as usize
        };
        let mut own = [0; 3];
        let cut_before = made.cut[0];
        made.raw.push_str(&format!("running {tests} tests\n"));
        for test in 0..done {
            // A result printed in a run that has none is taken for its own
            let may_print = noise && ends && made.cut[0] == cut_before;
            match random(12) {
                0 if may_print => made.raw.push_str("test result: ok. 70 passed; 0 failed\n"),
                1 if may_print => made.raw.push_str("test ui/x.rs ... ok\n....\n"),
                2 if around.len() < 2 => {
                    let around = [around, &[tests]].concat();
                    add_run(random, made, &around, noise);
                }
                _ => {}
            }
            let verdict = random(6).saturating_sub(3) as usize;
            own[verdict] += 1;
            if named || verdict == 1 {
                let word = ["ok", "FAILED", "ignored"][verdict];
                made.raw.push_str(&format!("test t{test} ... {word}\n"));
            }
        }
        let [passed, failed, ignored] = own;
        if ends {
            let word = if failed > 0 { "FAILED" } else { "ok" };
            made.raw.push_str(&format!("\ntest result: {word}. {passed} passed; {failed} failed; {ignored} ignored; 0 measured; 0 filtered out\n\n"));
            made.total[0] += passed;
            made.total[1] += ignored;
        } else {
            let own = [1, tests, passed, ignored];
            (0..4).for_each(|i| made.cut[i] += own[i]);
            made.alike |= around.contains(&tests);
        }
    }

    /// Every test is in the output, in the total or in the line about unfinished runs,
    /// however the runs follow one another, wherever one is cut off and whatever a test
    /// prints or starts.
    #[test]
    fn no_test_is_left_out_of_the_counts() {
        let mut seed = 7u64;
        let mut random = |below: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % below.max(1)
        };
        let number = |line: &str, after: &str| -> usize {
            let before = line.split(after).next().filter(|b| b.len() < line.len());
            let word = before.and_then(|b| b.rsplit(' ').next());
            word.map_or(0, |word| word.parse().unwrap())
        };
        let mut compared = 0;
        for case in 0..6000 {
            let mut made = Made::default();
            let noise = case % 2 == 1;
            for _ in 0..1 + random(4) {
                add_run(&mut random, &mut made, &[], noise);
            }
            // Then a line that looks like a result can be on either of the two runs
            if noise && made.alike {
                continue;
            }
            let raw = &made.raw;
            let out = filtered(&mut CargoFilter::new(true), &[(false, raw)], false);
            let failed = |text: &str| text.matches("... FAILED").count();
            assert_eq!(failed(&out), failed(raw), "case {case}:\n{raw}");

            let total = out
                .lines()
                .rfind(|line| line.starts_with("test result: FAILED."));
            let total = [" passed", " ignored"].map(|what| number(total.unwrap_or(""), what));
            assert_eq!(total, made.total, "case {case}:\n{raw}\n=>\n{out}");

            let [runs, tests, passed, ignored] = made.cut;
            let line = out
                .lines()
                .find(|line| line.contains(" no \"test result\" line"));
            let begins = match (runs, tests) {
                (0, _) => String::new(),
                (1, 1) => "  a run of 1 test has".to_string(),
                (1, _) => format!("  a run of {tests} tests has"),
                _ => format!("  {runs} runs with {tests} tests have"),
            };
            assert_eq!(line.is_some(), runs > 0, "case {case}:\n{raw}\n=>\n{out}");
            let line = line.unwrap_or("");
            assert!(line.starts_with(&begins), "case {case}:\n{raw}\n=>\n{out}");
            if !noise && !made.alike {
                let told = [" passed", " ignored"].map(|what| number(line, what));
                assert_eq!(told, [passed, ignored], "case {case}:\n{raw}\n=>\n{out}");
                compared += usize::from(runs > 0);
            }
        }
        assert!(compared > 500, "{compared}");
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
