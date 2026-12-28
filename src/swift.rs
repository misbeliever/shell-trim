use std::process::{Command, ExitCode};

use crate::cli::ExecTrimOptions;
use crate::stream::{Filter, Keep};
use crate::wrap::Tool;

pub fn run(bin: &str, opts: &ExecTrimOptions) -> Result<ExitCode, String> {
    let subcmd = if bin == "swiftc" {
        "swiftc"
    } else {
        opts.args.first().map(|s| s.as_str()).unwrap_or("")
    };
    let mut command = Command::new(bin);
    command.args(&opts.args);
    let tool = Tool {
        program: bin,
        command,
        opts,
        event: Some(("swift", format!("{bin}:{subcmd}"), "swift")),
    };
    if opts.raw || !filters(bin, &opts.args) {
        return tool.passthrough();
    }
    tool.stream(&mut SwiftFilter::new(subcmd == "test"))
}

/// Whether `trm swift` or `trm swiftc` with these arguments filters the output. `swiftc`
/// output is its diagnostics or what was asked for: nothing to hide.
pub(crate) fn filters(bin: &str, args: &[String]) -> bool {
    bin == "swift"
        && matches!(args.first().map(String::as_str), Some("build" | "test"))
        && !has_swift_payload_flag(args)
}

fn has_swift_payload_flag(args: &[String]) -> bool {
    args.iter().any(|arg| {
        matches!(
            arg.as_str(),
            "--show-bin-path"
                | "--show-codecov-path"
                | "--list-tests"
                | "list-tests"
                | "--print-manifest-job-graph"
                | "--print-pif-manifest-graph"
                | "--help"
                | "-h"
                | "--version"
        )
    })
}

/// SwiftPM's own progress, as it lays it out. A line that only starts with the same word,
/// such as `Copy failed: …` from a build plugin or `Fetching user 42 …` from a test, is
/// not: anything unknown is shown.
fn is_build_noise(trimmed: &str) -> bool {
    if trimmed.is_empty() {
        return true;
    }
    // `[12/54] Compiling ...`, `[27 / 50] Demo`, `[Planning ...]`
    if let Some((inside, _)) = trimmed.strip_prefix('[').and_then(|r| r.split_once(']')) {
        let number = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
        let ratio = inside
            .split_once('/')
            .is_some_and(|(done, all)| number(done.trim()) && number(all.trim()));
        if ratio || inside.starts_with("Planning ") || inside.starts_with("Pre-planning ") {
            return true;
        }
    }
    if trimmed == "Planning build" {
        return true;
    }
    // `Building for debugging...`
    if let Some(mode) = trimmed
        .strip_prefix("Building for ")
        .and_then(|rest| rest.strip_suffix("..."))
    {
        return !mode.is_empty() && !mode.contains(' ');
    }
    false
}

/// SwiftPM fetching and resolving a dependency: `Fetching <url>`, `Fetched <url> from
/// cache (0.52s)`, `Computed <url> at 1.3.0 (0.40s)`, `Working copy of <url> resolved at
/// 1.3.0`, and so on.
fn is_resolution_line(trimmed: &str) -> bool {
    let words: Vec<&str> = trimmed.split(' ').collect();
    let url = |w: &str| w.contains("://") || w.starts_with('/') || w.starts_with("git@");
    // `(0.52s)` or `(2.52 sec)`
    let took = |rest: &[&str]| {
        let rest = rest.join(" ");
        rest.len() > 2 && rest.starts_with('(') && rest.ends_with(')') && !rest[1..].contains('(')
    };
    match words.as_slice() {
        ["Fetching" | "Updating", u]
        | ["Fetching", u, "from", "cache"]
        | ["Computing", "version", "for", u]
        | ["Creating", "working", "copy", "for", u]
        | ["Working", "copy", "of", u, "resolved", "at", _] => url(u),
        ["Fetched", u, "from", "cache", rest @ ..] | ["Fetched" | "Updated", u, rest @ ..] => {
            url(u) && took(rest)
        }
        ["Computed", u, "at", _, rest @ ..] => url(u) && took(rest),
        _ => false,
    }
}

/// Hides SwiftPM's progress and, for `swift test`, the lines of passing tests.
/// Anything unfamiliar is shown: it may be all a stalled run says.
#[derive(Default)]
struct SwiftFilter {
    test: bool,
    /// SwiftPM resolves dependencies before it builds: after that a `Fetching <path>`
    /// line is the program's own
    building: bool,
    /// The tests have begun, so SwiftPM has built everything: a `[2/5] …` line is a test's
    testing: bool,
    /// The last `[3/11] Testing …` of `--parallel`, which names each XCTest test once it is
    /// done and prints no total
    parallel: Option<(usize, usize)>,
    passed: usize,
    /// The total of each XCTest run: there is one for every test target
    totals: Vec<String>,
    /// A suite has just ended, so its total comes next, and whether it is the outermost one,
    /// whose total is that of the run
    ended: Option<bool>,
    /// The last total of any suite, for output without an outermost one
    last_total: Option<String>,
    xctest: Runs,
    swift_testing: Runs,
}

/// The runs of a test framework that have begun and have no total so far: a test that ends
/// its whole program leaves none.
#[derive(Default)]
struct Runs {
    any: bool,
    open: Vec<Began>,
}

/// The tests of a run so far.
#[derive(Default)]
struct Began {
    started: usize,
    /// Swift Testing counts these in its total, but they never start
    skipped: usize,
}

impl Runs {
    fn begin(&mut self) {
        self.any = true;
        self.open.push(Began::default());
    }

    fn end(&mut self, tests: usize) {
        // A test can start another run. The total then tells which of the two has ended
        let same = |run: &Began| run.started + run.skipped == tests;
        let at = self.open.iter().rposition(same);
        if let Some(at) = at.or(self.open.len().checked_sub(1)) {
            self.open.remove(at);
        }
    }

    /// `4 XCTest tests began in a run without a total`.
    fn without_total(&self, framework: &str) -> Option<String> {
        let runs = self.open.len();
        let tests: usize = self.open.iter().map(|run| run.started).sum();
        let (plural, what) = match (tests, runs) {
            (_, 0) => return None,
            (0, 1) => return Some(format!("  a run of {framework} has no total\n")),
            (0, _) => return Some(format!("  {runs} runs of {framework} have no total\n")),
            (1, _) => ("", "a run"),
            (_, 1) => ("s", "a run"),
            _ => ("s", "runs"),
        };
        Some(format!(
            "  {tests} {framework} test{plural} began in {what} without a total\n"
        ))
    }
}

/// The number that follows `before` in `line`, and what follows it. A test can print text
/// without a newline, so the line of a test framework begins anywhere in a line.
fn number_after<'a>(line: &'a str, before: &str) -> Option<(usize, &'a str)> {
    let (_, rest) = line.split_once(before)?;
    let end = rest.find(|c: char| !c.is_ascii_digit())?;
    Some((rest[..end].parse().ok()?, &rest[end..]))
}

/// The tests in the total of an XCTest suite: `Executed 4 tests, with 0 failures …`.
fn executed(line: &str) -> Option<usize> {
    let (tests, rest) = number_after(line, "Executed ")?;
    let with = rest.starts_with(" test, with ") || rest.starts_with(" tests, with ");
    (with && rest.contains(" unexpected) in ") && rest.ends_with(" seconds")).then_some(tests)
}

/// `[3/11] Testing DemoTests.T/testA`: how many tests are done, and how many there are.
fn parallel_step(line: &str) -> Option<(usize, usize)> {
    let (done, rest) = number_after(line.strip_prefix('[')?, "")?;
    let (all, rest) = number_after(rest.strip_prefix('/')?, "")?;
    rest.starts_with("] Testing ").then_some((done, all))
}

impl SwiftFilter {
    fn new(test: bool) -> Self {
        Self {
            test,
            ..Self::default()
        }
    }

    /// Counts the runs and their tests, wherever their lines begin.
    fn count(&mut self, line: &str) {
        if let Some((_, suite)) = line.split_once("Test Suite '") {
            let whole = ["All tests' ", "Selected tests' "]
                .iter()
                .find_map(|name| suite.strip_prefix(name));
            if whole.is_some_and(|event| event.starts_with("started at ")) {
                self.testing = true;
                self.xctest.begin();
            }
            if suite.contains("' passed at ") || suite.contains("' failed at ") {
                self.ended = Some(whole.is_some());
            }
        }
        if let Some((_, case)) = line.split_once("Test Case '")
            && (case.ends_with("' started.") || case.contains("' started at "))
        {
            self.testing = true;
            if let Some(run) = self.xctest.open.last_mut() {
                run.started += 1;
            }
        }
        let testing = &mut self.swift_testing;
        if let Some((_, event)) = line.split_once("\u{25C7} Test ") {
            if event == "run started." {
                self.testing = true;
                testing.begin();
            // One test can have several cases
            } else if event.ends_with(" started.")
                && !event.starts_with("case ")
                && let Some(run) = testing.open.last_mut()
            {
                run.started += 1;
            }
        }
        if let Some((_, event)) = line.split_once("\u{279C} Test ")
            && (event.ends_with(" skipped.") || event.contains(" skipped: "))
            && let Some(run) = testing.open.last_mut()
        {
            run.skipped += 1;
        }
        if let Some((tests, rest)) = number_after(line, " Test run with ")
            && (rest.contains(" passed after ") || rest.contains(" failed after "))
        {
            testing.end(tests);
        }
    }
}

impl Filter for SwiftFilter {
    fn line(&mut self, _stderr: bool, line: &str) -> Keep {
        if self.test {
            self.count(line.trim());
            // Only right after the end of a suite: a test can print such a line too
            if let Some(tests) = executed(line.trim_end())
                && let Some(whole) = self.ended.take()
            {
                // After other text the line is shown as it is
                let own = line.trim().starts_with("Executed ");
                let total = own.then(|| format!("{}\n", line.trim()));
                if whole {
                    self.xctest.end(tests);
                    self.totals.extend(total);
                } else {
                    self.last_total = total;
                }
                return if own { Keep::Progress } else { Keep::Show };
            }
        }
        if crate::stream::diagnostic(line)
            || (line.starts_with("Test Suite ") && line.contains(" failed"))
        {
            return Keep::Show;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Keep::Hide;
        }
        if self.test {
            // Swift Testing: `◇ Test f() started.`, `✔ Test f() passed after 0.001 seconds.`
            // After `✔`, or `✘` if a test failed
            if trimmed
                .split_once(' ')
                .is_some_and(|(_, rest)| rest.starts_with("Test run with "))
            {
                return Keep::Show;
            }
            let swift_testing = |mark: &str| {
                trimmed
                    .strip_prefix(mark)
                    .is_some_and(|rest| rest.starts_with("Test ") || rest.starts_with("Suite "))
            };
            if swift_testing("◇ ") && trimmed.ends_with(" started.") {
                return Keep::Progress;
            }
            if swift_testing("✔ ")
                && trimmed.contains(" passed after ")
                && trimmed.ends_with(" seconds.")
            {
                if trimmed.starts_with("✔ Test ") {
                    self.passed += 1;
                }
                return Keep::Hide;
            }
            // `Test Suite 'T' started at 2026-12-24 17:41:35.581.`, and `passed at`
            if let Some(rest) = trimmed.strip_prefix("Test Suite '")
                && (rest.contains("' started at ") || rest.contains("' passed at "))
            {
                return Keep::Hide;
            }
            // `Test Case '-[T testA]' passed (0.001 seconds).` and `started.`; on Linux
            // `Test Case 'T.testA' passed (0.001 seconds)` and `started at <date>`
            if let Some(rest) = trimmed.strip_prefix("Test Case '") {
                let took = rest.ends_with(" seconds).") || rest.ends_with(" seconds)");
                if rest.contains("' passed (") && took {
                    self.passed += 1;
                    return Keep::Hide;
                }
                if rest.ends_with("' started.") || rest.contains("' started at ") {
                    return Keep::Progress;
                }
            }
        }
        // `Build complete! (2.52 sec)`
        let complete = trimmed == "Build complete!"
            || trimmed
                .strip_prefix("Build complete! (")
                .is_some_and(|rest| rest.ends_with(')'));
        // Progress starts at the margin; indented text belongs to a diagnostic
        let margin = !line.starts_with(char::is_whitespace);
        let progress = margin && is_build_noise(trimmed);
        self.building |= progress;
        let resolving = margin && !self.building && is_resolution_line(trimmed);
        let noise = (progress || resolving || margin && self.test && complete) && !self.testing;
        if noise && self.test {
            self.parallel = parallel_step(trimmed).or(self.parallel);
        }
        if noise { Keep::Progress } else { Keep::Show }
    }

    fn summary(&mut self, success: bool, shown_stdout: bool) -> Option<String> {
        // With `--filter`, targets without a matching test say nothing of interest
        let some = |total: &String| !total.starts_with("Executed 0 tests, ");
        if self.totals.iter().any(some) {
            self.totals.retain(some);
        }
        self.totals.dedup_by(|a, b| !some(a) && !some(b));
        let mut summary = self.totals.concat();
        if let Some((done, all)) = self.parallel {
            summary.insert_str(
                0,
                &format!("{done} of {all} XCTest tests ran in parallel\n"),
            );
        }
        if !self.xctest.any {
            summary.extend(self.last_total.take());
        }
        summary.extend(self.xctest.without_total("XCTest"));
        summary.extend(self.swift_testing.without_total("Swift Testing"));
        if !summary.is_empty() {
            return Some(summary);
        }
        if !self.test || !success || shown_stdout {
            return None;
        }
        // Without any, the name given to `--filter` matched no test: SwiftPM says so on stderr
        (self.passed > 0).then(|| format!("All {} tests passed.\n", self.passed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::filtered;

    #[test]
    fn trims_swift_build_noise_and_keeps_errors() {
        let raw = "\
Building for debugging...
[1/12] Compiling DictationCore Backend.swift
[2/12] Compiling MurMew App.swift
Sources/App.swift:12:9: error: cannot find 'foo' in scope
        foo()
        ^~~
[3/12] Linking MurMew
";
        let trimmed = filtered(&mut SwiftFilter::new(false), &[(false, raw)], false);
        assert!(trimmed.contains("error: cannot find 'foo' in scope"));
        assert!(trimmed.contains("foo()"));
        assert!(!trimmed.contains("[1/12] Compiling"));
        assert!(!trimmed.contains("Building for debugging"));
    }

    #[test]
    fn diagnostics_take_priority_over_progress() {
        let warnings = "Compiling warning: preserve this diagnostic\n[1/2] Compiling test.swift:4: error: failed\n[2/2] Linking note: see above\nTest Suite 'Demo' failed at 10:00\n";
        let input = format!("[1/2] Compiling Regular.swift\n{warnings}[2/2] Linking Demo\n");
        for test in [false, true] {
            assert_eq!(
                filtered(&mut SwiftFilter::new(test), &[(false, &input)], true),
                warnings
            );
        }
    }

    #[test]
    fn hides_the_newer_swiftpm_progress_lines() {
        let progress = "\
[1 / 5]
[27 / 50]
[40 / 55] Demo
[Pre-planning 1 / 66]
[Planning deferred tasks]
";
        let kept = "[error] not progress\n[a / b]\n";
        let pieces = [(false, progress), (false, kept)];
        assert_eq!(filtered(&mut SwiftFilter::new(false), &pieces, false), kept);
    }

    #[test]
    fn trims_xctest_and_swift_testing_passes_but_keeps_failures() {
        let raw = "\
Building for debugging...
[1/4] Compiling Tests
Build complete! (0.42s)
Test Suite 'All tests' started at 2026-11-26 10:00:00.000.
Test Case '-[FooTests testOne]' started.
Test Case '-[FooTests testOne]' passed (0.001 seconds).
Test Case '-[FooTests testTwo]' started.
Sources/Tests.swift:42: error: -[FooTests testTwo] : XCTAssertEqual failed: (\"1\") is not equal to (\"2\")
Test Case '-[FooTests testTwo]' failed (0.003 seconds).
Test Suite 'All tests' failed at 2026-11-26 10:00:00.004.
Executed 2 tests, with 1 failure (0 unexpected) in 0.004 (0.005) seconds
";
        let trimmed = filtered(&mut SwiftFilter::new(true), &[(false, raw)], false);
        assert!(!trimmed.contains("testOne"));
        assert!(!trimmed.contains("[1/4] Compiling"));
        assert!(trimmed.contains("XCTAssertEqual failed"));
        assert!(trimmed.contains("testTwo]' failed"));
        assert!(trimmed.contains("Executed 2 tests, with 1 failure"));
    }

    #[test]
    fn only_lines_laid_out_as_swiftpms_own_are_hidden() {
        // As SwiftPM 6.4 prints them when piped, with thin spaces around the slash
        let progress = "\
Fetching https://github.com/apple/swift-argument-parser.git
Fetching https://github.com/apple/swift-argument-parser.git from cache
Fetched https://github.com/apple/swift-argument-parser.git from cache (0.52s)
Computing version for https://github.com/apple/swift-argument-parser.git
Computed https://github.com/apple/swift-argument-parser.git at 1.3.0 (0.40s)
Creating working copy for https://github.com/apple/swift-argument-parser.git
Working copy of https://github.com/apple/swift-argument-parser.git resolved at 1.3.0
Building for debugging...
[Planning deferred tasks]
[18\u{2009}/\u{2009}26]
[19\u{2009}/\u{2009}27] Demo
";
        let test_progress = "\
Build complete! (2.52 sec)
Test Suite 'All tests' started at 2026-12-24 17:41:35.581.
Test Case '-[DemoTests.T testA]' started.
Test Case '-[DemoTests.T testA]' passed (0.001 seconds).
Test Suite 'T' passed at 2026-12-24 17:41:35.664.
\u{25C7} Test run started.
\u{25C7} Test example() started.
\u{2714} Test example() passed after 0.001 seconds.
\u{2714} Suite Things passed after 0.002 seconds.
Test Case 'DemoTests.testLinux' started at 2026-12-24 17:41:35.583
Test Case 'DemoTests.testLinux' passed (0.001 seconds)
";
        // What a build plugin or a test prints can start with the same words
        let theirs = "\
Fetching user 42 from fixture failed: timeout
Fetching https://example.com/foo.git failed: 403
Copy of config missing, falling back to defaults
Copy failed: resources/config.json not found
Computed checksum mismatch for artifact libfoo.zip
Compiling the fixture database
Linking failed: undefined symbol _foo
Building for production failed
\u{2714} migrated 3 rows
\u{25C7} waiting for the server
Test Suite 'Helpers' is not a real suite
Updating /var/lib/app/cache.db
Fetching /api/v1/users/42
";
        for test in [false, true] {
            for stderr in [false, true] {
                let shown = filtered(
                    &mut SwiftFilter::new(test),
                    &[
                        (stderr, progress),
                        (stderr, test_progress),
                        (stderr, theirs),
                    ],
                    false,
                );
                let expected = if test {
                    format!(
                        "{theirs}  2 XCTest tests began in a run without a total\n  1 Swift Testing test began in a run without a total\n"
                    )
                } else {
                    format!("{test_progress}{theirs}")
                };
                assert_eq!(shown, expected, "test={test} stderr={stderr}");
            }
        }
    }

    /// Output of `swift test` 6.4: a run per target and framework, each with its own total.
    #[test]
    fn each_run_has_its_total_or_is_said_to_have_none() {
        let start =
            |suite: &str| format!("Test Suite '{suite}' started at 2026-12-28 04:56:30.630.\n");
        let end = |suite: &str, total: &str| {
            format!("Test Suite '{suite}' passed at 2026-12-28 04:56:30.634.\n\t {total}\n")
        };
        let case = |test: &str| {
            format!(
                "Test Case '-[{test}]' started.\nTest Case '-[{test}]' passed (0.001 seconds).\n"
            )
        };
        let executed = |n: usize| {
            format!("Executed {n} tests, with 0 failures (0 unexpected) in 0.001 (0.001) seconds")
        };
        let suite =
            |name: &str| start(name) + &case("A a") + &case("A b") + &end(name, &executed(2));
        let whole = start("All tests")
            + &start("D.xctest")
            + &suite("A")
            + &suite("B")
            + &end("D.xctest", &executed(4))
            + &end("All tests", &executed(4));
        // `B` crashes in its second test
        let cut = start("All tests")
            + &start("D.xctest")
            + &suite("A")
            + &start("B")
            + &case("B c")
            + "Test Case '-[B d]' started.\n";
        let crash = "D/A.swift:3: Fatal error: boom\n";
        let testing = "◇ Test run started.\n◇ Test one() started.\n◇ Test two() started.\n✔ Test one() passed after 0.001 seconds.\n";
        let ended =
            "✘ Test run with 2 tests in 0 suites failed after 0.001 seconds with 1 issue.\n";
        let skipped =
            "➜ Suite Off skipped.\n➜ Test c() skipped.\n➜ Test d(_:) skipped: \"later\"\n";
        let theirs = "[2/5] connecting\nExecuted 5 tests, with 2 failures in my runner\nExecuted 5 tests, with 0 failures (0 unexpected) in 0.001 (0.001) seconds\nBuild complete!\nBuilding for debugging...\n";
        let (two, four) = (executed(2) + "\n", executed(4) + "\n");
        let none = start("All tests") + &end("All tests", &executed(0));
        let no_total = "  4 XCTest tests began in a run without a total\n";
        for (raw, expected) in [
            (whole.clone(), four.clone()),
            (format!("{whole}{whole}"), format!("{four}{four}")),
            (format!("{cut}{crash}"), format!("{crash}{no_total}")),
            (
                format!("{cut}{crash}{whole}"),
                format!("{crash}{four}{no_total}"),
            ),
            (format!("{whole}{testing}{ended}"), format!("{ended}{four}")),
            (
                format!("{whole}{testing}{crash}{testing}{ended}"),
                format!(
                    "{crash}{ended}{four}  2 Swift Testing tests began in a run without a total\n"
                ),
            ),
            // The total before a crash is that of another run
            (format!("{whole}{cut}"), format!("{four}{no_total}")),
            // What a test printed last stands before the first line of the next target
            (
                format!("{whole}..{whole}"),
                format!("..{}{four}{four}", start("All tests")),
            ),
            (
                format!("{cut}..{whole}x{testing}"),
                format!(
                    "..{}x◇ Test run started.\n{four}{no_total}  2 Swift Testing tests began in a run without a total\n",
                    start("All tests")
                ),
            ),
            // `--filter`, which matches nothing in one target
            (
                format!("{none}{cut}{none}{whole}").replace("All tests", "Selected tests"),
                format!("{four}{no_total}"),
            ),
            (
                format!("{none}{none}"),
                "Executed 0 tests, with 0 failures (0 unexpected) in 0.001 (0.001) seconds\n"
                    .to_string(),
            ),
            // A class can have the name of its target, and a test can start another run
            (whole.replace("D.xctest", "B"), four.clone()),
            (
                start("All tests")
                    + &start("A")
                    + &case("A own")
                    + &cut.replace("'A'", "'Z'")
                    + &end("A", &executed(1))
                    + &end("All tests", &executed(1)),
                format!("{}\n{no_total}", executed(1)),
            ),
            // A run with a total is whole, however its tests are counted
            (
                whole.replace("Executed 4", "Executed 3"),
                executed(3) + "\n",
            ),
            (
                format!("{testing}{testing}{}", ended.replace('✘', "✔") + ended),
                ended.replace('✘', "✔") + ended,
            ),
            (
                start("All tests"),
                "  a run of XCTest has no total\n".to_string(),
            ),
            // `exit(0)` before the first test: nothing else tells it from a run that passed
            (
                format!("{whole}{}{}", start("All tests"), start("All tests")),
                format!("{four}  2 runs of XCTest have no total\n"),
            ),
            (
                format!("{testing}{ended}\u{25C7} Test run started.\n"),
                format!("{ended}  a run of Swift Testing has no total\n"),
            ),
            (
                format!("{cut}{cut}"),
                "  8 XCTest tests began in runs without a total\n".to_string(),
            ),
            // Skipped tests are in a total, but never begin
            (
                format!(
                    "{testing}{skipped}{}{testing}",
                    ended.replace("2 tests", "4 tests")
                ),
                format!(
                    "{skipped}{}  2 Swift Testing tests began in a run without a total\n",
                    ended.replace("2 tests", "4 tests")
                ),
            ),
            (
                format!("{testing}{skipped}{testing}{ended}"),
                format!("{skipped}{ended}  2 Swift Testing tests began in a run without a total\n"),
            ),
            // A test can start another run, which is cut off: the total is that of its own
            (
                format!("{testing}\u{25C7} Test run started.\n\u{25C7} Test x() started.\n{ended}"),
                format!("{ended}  1 Swift Testing test began in a run without a total\n"),
            ),
            (
                format!(
                    "{testing}{skipped}\u{25C7} Test run started.\n\u{25C7} Test x() started.\n{}",
                    ended.replace("2 tests", "4 tests")
                ),
                format!(
                    "{skipped}{}  1 Swift Testing test began in a run without a total\n",
                    ended.replace("2 tests", "4 tests")
                ),
            ),
            // What a test prints is no total and no progress, however it looks
            (
                whole.replacen("Test Case", &format!("{theirs}Test Case"), 1),
                format!("{theirs}{four}"),
            ),
            (
                format!("{testing}{theirs}{ended}"),
                format!("{theirs}{ended}"),
            ),
            (
                whole.replace("\t Executed", "log Executed"),
                format!("log {two}log {two}log {four}log {four}"),
            ),
            // Text without a newline stands before any line
            (
                whole
                    .replace("Test Case", "log Test Case")
                    .replace("Test Suite 'All tests'", "done Test Suite 'All tests'"),
                whole
                    .replace("Test Case", "log Test Case")
                    .lines()
                    .filter(|line| line.starts_with("log "))
                    .map(|line| format!("{line}\n"))
                    .fold(format!("done {}", start("All tests")), |all, line| {
                        all + &line
                    })
                    + "done Test Suite 'All tests' passed at 2026-12-28 04:56:30.634.\n"
                    + &four,
            ),
            (format!("{testing}busy {ended}"), format!("busy {ended}")),
        ] {
            let out = filtered(&mut SwiftFilter::new(true), &[(false, &raw)], false);
            assert_eq!(out, expected, "{raw}");
        }
    }

    /// `--parallel` names each XCTest test when it is done, and prints no total.
    #[test]
    fn tests_run_in_parallel_are_counted() {
        let run =
            |raw: &str, success| filtered(&mut SwiftFilter::new(true), &[(false, raw)], success);
        let raw = "[4/5] Linking Demo\nBuild complete! (2.52 sec)\n[1/3] Testing D.T/testA\n[2/3] Testing D.T/testB\n[3/3] Testing D.T/testC\n";
        let none = "\u{25C7} Test run started.\n\u{2714} Test run with 0 tests in 0 suites passed after 0.001 seconds.\n";
        let shown = none.lines().last().unwrap();
        assert_eq!(
            run(&format!("{raw}{none}"), true),
            format!("{shown}\n3 of 3 XCTest tests ran in parallel\n")
        );
        assert_eq!(run(raw, true), "3 of 3 XCTest tests ran in parallel\n");
        // What SwiftPM wrote to the other stream can arrive in between
        let pieces = [(false, raw), (true, "Build complete! (2.52 sec)\n")];
        assert_eq!(
            filtered(&mut SwiftFilter::new(true), &pieces, true),
            "3 of 3 XCTest tests ran in parallel\n"
        );
        // A failing test's own run follows, with a total for that test alone
        let failed = "Test Suite 'Selected tests' started at 2026-12-28 11:06:33.011.\nTest Case '-[D.T testB]' started.\nA.swift:6: error: -[D.T testB] : failed - boom\nTest Case '-[D.T testB]' failed (0.391 seconds).\nTest Suite 'Selected tests' failed at 2026-12-28 11:06:33.408.\n\t Executed 1 test, with 1 failure (0 unexpected) in 0.391 (0.396) seconds\n";
        let out = run(&format!("{raw}{failed}"), false);
        assert!(out.contains("failed - boom"), "{out}");
        assert!(
            out.ends_with("3 of 3 XCTest tests ran in parallel\nExecuted 1 test, with 1 failure (0 unexpected) in 0.391 (0.396) seconds\n"),
            "{out}"
        );
    }

    #[test]
    fn no_test_that_ran_is_not_called_a_pass() {
        // The name given to `--filter` matched nothing, which SwiftPM says on stderr
        let pieces = [
            (true, "[4/5] Linking Demo\nBuild complete! (2.52 sec)\n"),
            (true, "warning: No matching test cases were run\n"),
        ];
        assert_eq!(
            filtered(&mut SwiftFilter::new(true), &pieces, true),
            "warning: No matching test cases were run\n"
        );
    }
}
