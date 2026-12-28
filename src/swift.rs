use std::collections::VecDeque;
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
        event: Some(("swift", crate::cargo_cmd::event_key(bin, subcmd), "swift")),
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

/// What follows `[12/54]` in SwiftPM's older build system and with `swift test --parallel`.
const NATIVE_STEPS: &[&str] = &[
    " Applying ",
    " Archiving ",
    " Compiling ",
    " Copying ",
    " Emitting module ",
    " Linking ",
    " Merging module ",
    " Planning build",
    " Testing ",
    " Wrapping AST ",
    " Write ",
];

/// SwiftPM's own progress, as it lays it out. A line that only starts with the same word,
/// such as `Copy failed: …` from a build plugin or `Fetching user 42 …` from a test, is
/// not: anything unknown is shown.
fn is_build_noise(trimmed: &str) -> bool {
    if trimmed.is_empty() {
        return true;
    }
    // `[27 / 50] Demo`, or `[12/54] Compiling ...` from the older build system. A build plugin
    // numbers its steps as well, so after `[12/54]` only SwiftPM's own words count
    if let Some((inside, rest)) = trimmed.strip_prefix('[').and_then(|r| r.split_once(']')) {
        let named = rest.is_empty()
            && matches!(
                inside,
                "Starting"
                    | "Computing dependencies"
                    | "Constructing description"
                    | "Using on-disk description"
            );
        let number = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
        let ratio = inside.split_once('/').is_some_and(|(done, all)| {
            let spaced =
                done.ends_with(char::is_whitespace) && all.starts_with(char::is_whitespace);
            number(done.trim())
                && number(all.trim())
                && (spaced || NATIVE_STEPS.iter().any(|step| rest.starts_with(step)))
        });
        return named
            || ratio
            || inside.starts_with("Planning ")
            || inside.starts_with("Pre-planning ");
    }
    matches!(
        trimmed,
        "Planning build" | "Building for debugging..." | "Building for production..."
    )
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
    /// A suite has just ended, so its total comes next. `true` for the outermost one, whose
    /// total is that of the run
    ended: Option<bool>,
    /// The line before was the total of a run. With `--parallel -v` SwiftPM puts an empty line
    /// after each
    after_total: bool,
    xctest: Runs,
    swift_testing: Runs,
    /// In a Swift Testing event for a test whose name goes on in the next line
    split_name: bool,
    /// The last hidden lines of the build, for one that fails and does not say why
    held: VecDeque<String>,
    explained: bool,
}

const HELD: usize = 5;

/// The runs of a test framework that have begun and have no total so far: a test that ends
/// its whole program leaves none.
#[derive(Default)]
struct Runs {
    open: Vec<Began>,
}

/// The tests of a run so far.
#[derive(Default)]
struct Began {
    started: usize,
    /// Swift Testing counts these in its total, but they never start
    skipped: usize,
    /// The names of those that have not ended
    running: Vec<String>,
    /// The XCTest suites that have begun
    suites: Vec<String>,
}

impl Runs {
    fn begin(&mut self) {
        self.open.push(Began::default());
    }

    /// Ends the run a total of Swift Testing is from, if any: a test can print one, or start
    /// another run. The number tells which has ended. The tests seen can be others than those
    /// of the run, as with `-q`, which names none, or if a test printed such a name. But the
    /// test that prints a total has not ended, and all have before the run's own.
    fn end(&mut self, tests: usize) {
        let seen = |run: &Began| run.started + run.skipped;
        let last = self.open.last().is_some_and(|run| {
            let running = run.running.len();
            running == 0 || seen(run) - running == tests
        });
        let at = self.open.iter().rposition(|run| seen(run) == tests);
        if let Some(at) = at.or(last.then(|| self.open.len() - 1)) {
            self.open.remove(at);
        }
    }

    /// `4 XCTest tests began in a run without a total; not finished: -[D.T testB]`.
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
        let mut line =
            format!("  {tests} {framework} test{plural} began in {what} without a total");
        // Often nothing else says which test ended the program
        let running: Vec<&str> = self
            .open
            .iter()
            .flat_map(|run| run.running.iter().map(String::as_str))
            .collect();
        if !running.is_empty() {
            let named = running.len().min(NAMES);
            line.push_str(&format!("; not finished: {}", running[..named].join(", ")));
            if running.len() > named {
                line.push_str(&format!(" and {} more", running.len() - named));
            }
        }
        line.push('\n');
        Some(line)
    }
}

/// How many unfinished tests are named: Swift Testing starts many at once.
const NAMES: usize = 5;

/// The marks of Swift Testing: the usual one, then that of Apple's SF Symbols font, which it
/// uses where the font is installed.
const STARTED: [char; 2] = ['\u{25C7}', '\u{1007C8}'];
const PASSED: [char; 2] = ['\u{2714}', '\u{10105B}'];
const SKIPPED: [char; 2] = ['\u{279C}', '\u{10065F}'];

/// A line of Swift Testing: what stands before it, its mark, and the event, such as
/// `Test f() started.` One space follows the mark, or two after an SF Symbol. A test can
/// print text without a newline, so it begins anywhere in a line.
fn event(line: &str) -> Option<(&str, char, &str)> {
    line.char_indices().find_map(|(at, mark)| {
        if mark.is_ascii() {
            return None;
        }
        let rest = line[at + mark.len_utf8()..].strip_prefix(' ')?;
        let event = rest.strip_prefix(' ').unwrap_or(rest);
        (event.starts_with("Test ") || event.starts_with("Suite ")).then_some((
            &line[..at],
            mark,
            event,
        ))
    })
}

/// The number that follows `before` in `line`, and what follows it. A test can print text
/// without a newline, so the line of a test framework begins anywhere in a line.
fn number_after<'a>(line: &'a str, before: &str) -> Option<(usize, &'a str)> {
    let (_, rest) = line.split_once(before)?;
    let end = rest.find(|c: char| !c.is_ascii_digit())?;
    Some((rest[..end].parse().ok()?, &rest[end..]))
}

/// Whether this is the total of an XCTest suite: `Executed 4 tests, with 0 failures …`.
fn is_total(line: &str) -> bool {
    number_after(line, "Executed ").is_some_and(|(_, rest)| {
        let with = rest.starts_with(" test, with ") || rest.starts_with(" tests, with ");
        with && rest.contains(" unexpected) in ") && rest.ends_with(" seconds")
    })
}

/// Whether a test of Swift Testing has ended: its name, ` with 3 test cases` if it has some,
/// then what became of it. A message about a test that goes on can hold ` after ` too.
fn has_ended(test: &str, name: &str) -> bool {
    let Some(rest) = test.strip_prefix(name) else {
        return false;
    };
    let cases = rest
        .strip_prefix(" with ")
        .and_then(|rest| number_after(rest, ""))
        .and_then(|(_, rest)| rest.strip_prefix(" test case"))
        .map(|rest| rest.strip_prefix('s').unwrap_or(rest));
    let ends = [" passed after ", " failed after ", " was cancelled after "];
    ends.iter()
        .any(|end| cases.unwrap_or(rest).starts_with(end))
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

    /// Follows the XCTest suites, wherever their lines begin. `false` for an end that no suite
    /// can have now: a test printed it.
    fn suite(&mut self, line: &str) -> bool {
        let Some((_, suite)) = line.rsplit_once("Test Suite '") else {
            return true;
        };
        let Some((name, event)) = suite.split_once("' ") else {
            return true;
        };
        let whole = matches!(name, "All tests" | "Selected tests");
        if event.starts_with("started at ") {
            if whole {
                self.testing = true;
                self.xctest.begin();
            }
            if let Some(run) = self.xctest.open.last_mut() {
                run.suites.push(name.to_string());
            }
        } else if event.starts_with("passed at ") || event.starts_with("failed at ") {
            // A suite ends after its last test, so one whose test goes on did not print this
            let runs = &mut self.xctest.open;
            let at = runs
                .iter()
                .rposition(|run| run.running.is_empty() && run.suites.iter().any(|s| s == name));
            self.ended = at.map(|_| whole);
            if let Some(at) = at.filter(|_| whole) {
                runs.remove(at);
            }
            return self.ended.is_some();
        }
        true
    }

    /// Counts the tests of XCTest, wherever their lines begin.
    fn case(&mut self, line: &str) {
        let Some((_, case)) = line.rsplit_once("Test Case '") else {
            return;
        };
        if let Some((name, _)) = case
            .split_once("' started")
            .filter(|(_, rest)| *rest == "." || rest.starts_with(" at "))
        {
            self.testing = true;
            if let Some(run) = self.xctest.open.last_mut() {
                run.started += 1;
                run.running.push(name.to_string());
            }
        // Not `measured […]`, which comes while the test runs
        } else if let Some((name, event)) = case.split_once("' ")
            && ["passed (", "failed (", "skipped ("]
                .iter()
                .any(|end| event.starts_with(end))
        {
            // XCTest runs one test after another, so what began after this one is only what
            // it printed
            for run in self.xctest.open.iter_mut().rev() {
                if let Some(at) = run.running.iter().rposition(|open| open == name) {
                    run.running.truncate(at);
                    break;
                }
            }
        }
    }

    /// Counts the runs and tests of Swift Testing, wherever their lines begin.
    fn event(&mut self, line: &str) {
        let testing = &mut self.swift_testing;
        let Some((_, mark, event)) = event(line) else {
            // The end of a name with a newline in it, and what became of the test
            if self.split_name
                && let Some((_, event)) = line.split_once("\" ")
            {
                self.split_name = false;
                if let Some(run) = testing.open.last_mut() {
                    run.started += usize::from(event == "started.");
                    run.skipped += usize::from(event.starts_with("skipped"));
                }
            }
            return;
        };
        self.split_name = false;
        let Some(test) = event.strip_prefix("Test ") else {
            return;
        };
        if test == "run started." && STARTED.contains(&mark) {
            self.testing = true;
            testing.begin();
            return;
        }
        if let Some((tests, rest)) = number_after(test, "run with ")
            && (rest.contains(" passed after ") || rest.contains(" failed after "))
        {
            testing.end(tests);
            return;
        }
        let Some(run) = testing.open.last_mut() else {
            return;
        };
        if test.starts_with('"') && !test[1..].contains("\" ") {
            self.split_name = true;
        // One test can have several cases
        } else if STARTED.contains(&mark) {
            if let Some(name) = test.strip_suffix(" started.")
                && !test.starts_with("case ")
            {
                run.started += 1;
                run.running.push(name.to_string());
            }
        } else if SKIPPED.contains(&mark)
            && (test.ends_with(" skipped.") || test.contains(" skipped: "))
        {
            run.skipped += 1;
        } else {
            let name = |name: &String| has_ended(test, name);
            let mut runs = testing.open.iter_mut().rev();
            if let Some((run, at)) =
                runs.find_map(|run| run.running.iter().position(name).map(|at| (run, at)))
            {
                run.running.remove(at);
            }
        }
    }

    /// Keeps a hidden line of the build in case nothing else tells why it failed.
    fn hold(&mut self, line: &str) {
        if self.held.len() == HELD {
            self.held.pop_front();
        }
        self.held.push_back(line.to_string());
    }

    fn judge(&mut self, line: &str) -> Keep {
        let trimmed = line.trim();
        let after_total = std::mem::take(&mut self.after_total);
        if self.test {
            self.case(trimmed);
            self.event(trimmed);
            if !self.suite(trimmed) {
                return Keep::Show;
            }
            // Only right after the end of a suite: a test can print such a line too
            if is_total(line.trim_end())
                && let Some(whole) = self.ended.take()
            {
                self.after_total = whole;
                // After other text the line is shown as it is
                if !trimmed.starts_with("Executed ") {
                    return Keep::Show;
                }
                if whole {
                    self.totals.push(format!("{trimmed}\n"));
                }
                return Keep::Progress;
            }
        }
        if crate::stream::diagnostic(line)
            || (line.starts_with("Test Suite ") && line.contains(" failed"))
        {
            return Keep::Show;
        }
        if trimmed.is_empty() {
            // An empty line can be part of a failure's message, or what a test printed
            return if self.testing && !after_total {
                Keep::Show
            } else {
                Keep::Hide
            };
        }
        if self.test {
            // Swift Testing: `◇ Test f() started.`, `✔ Test f() passed after 0.001 seconds.`
            if let Some(("", mark, event)) = event(trimmed)
                && !event.starts_with("Test run with ")
            {
                if STARTED.contains(&mark) && event.ends_with(" started.") {
                    return Keep::Progress;
                }
                if PASSED.contains(&mark)
                    && event.contains(" passed after ")
                    && event.ends_with(" seconds.")
                {
                    self.passed += usize::from(event.starts_with("Test "));
                    return Keep::Hide;
                }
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
        if !noise {
            return Keep::Show;
        }
        if self.test {
            self.parallel = parallel_step(trimmed).or(self.parallel);
        }
        self.hold(line);
        Keep::Progress
    }
}

impl Filter for SwiftFilter {
    fn line(&mut self, _stderr: bool, line: &str) -> Keep {
        let keep = self.judge(line);
        self.explained |=
            matches!(keep, Keep::Show) && line.to_ascii_lowercase().contains("error:");
        keep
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
        summary.extend(self.xctest.without_total("XCTest"));
        summary.extend(self.swift_testing.without_total("Swift Testing"));
        // A build tool can fail without a reason, or with one that looked like progress
        if !success && !self.testing && !self.explained && !self.held.is_empty() {
            summary.push_str("[trm: last hidden lines:]\n");
            for line in &self.held {
                summary.push_str(&format!("{line}\n"));
            }
        }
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
[Computing dependencies]
[Constructing description]
[Using on-disk description]
[Starting]
";
        let kept = "[error] not progress\n[a / b]\n[Starting] the server\n[2/3] schema has no field id\n[1/3] Generating models\nBuilding for iOS...\n";
        let pieces = [(false, progress), (false, kept)];
        assert_eq!(filtered(&mut SwiftFilter::new(false), &pieces, true), kept);
    }

    #[test]
    fn a_failure_nothing_explains_shows_the_last_hidden_lines() {
        let run = |test, raw: &str, success| {
            filtered(&mut SwiftFilter::new(test), &[(false, raw)], success)
        };
        let steps: String = (1..8)
            .map(|n| format!("[{n}/9] Compiling A a{n}.swift\n"))
            .collect();
        let last = &steps[steps.find("[3/9]").unwrap()..];
        for test in [false, true] {
            assert_eq!(run(test, &steps, true), "");
            assert_eq!(
                run(test, &format!("{steps}gen: done\n"), false),
                format!("gen: done\n[trm: last hidden lines:]\n{last}")
            );
            let error = "a.swift:1:1: error: no\n";
            assert_eq!(run(test, &format!("{steps}{error}"), false), error);
        }
        // A test that failed is not a build that did
        let failed = "\u{25C7} Test run started.\n\u{25C7} Test a() started.\n";
        assert_eq!(
            run(true, &format!("{steps}{failed}"), false),
            "  1 Swift Testing test began in a run without a total; not finished: a()\n"
        );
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
Test Suite 'T' started at 2026-12-24 17:41:35.581.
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
                    true,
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
        let no_total = "  4 XCTest tests began in a run without a total; not finished: -[B d]\n";
        let began = "  2 Swift Testing tests began in a run without a total; not finished: two()\n";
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
                format!("{crash}{ended}{four}{began}"),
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
                    "..{}x◇ Test run started.\n{four}{no_total}{began}",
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
                "  8 XCTest tests began in runs without a total; not finished: -[B d], -[B d]\n"
                    .to_string(),
            ),
            // Skipped tests are in a total, but never begin
            (
                format!(
                    "{testing}{skipped}{}{testing}",
                    ended.replace("2 tests", "4 tests")
                ),
                format!("{skipped}{}{began}", ended.replace("2 tests", "4 tests")),
            ),
            (
                format!("{testing}{skipped}{testing}{ended}"),
                format!("{skipped}{ended}{began}"),
            ),
            // A test can start another run, which is cut off: the total is that of its own
            (
                format!("{testing}\u{25C7} Test run started.\n\u{25C7} Test x() started.\n{ended}"),
                format!(
                    "{ended}  1 Swift Testing test began in a run without a total; not finished: x()\n"
                ),
            ),
            (
                format!(
                    "{testing}{skipped}\u{25C7} Test run started.\n\u{25C7} Test x() started.\n{}",
                    ended.replace("2 tests", "4 tests")
                ),
                format!(
                    "{skipped}{}  1 Swift Testing test began in a run without a total; not finished: x()\n",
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

    /// What a test prints can look like the lines of more tests than the run has, and `-q`
    /// names none. A run that has its total is not said to have none.
    #[test]
    fn a_total_ends_its_run_also_when_other_tests_were_seen() {
        let run =
            |raw: &str, success| filtered(&mut SwiftFilter::new(true), &[(false, raw)], success);
        let begins = "\u{25C7} Test run started.\n";
        let ended = |tests: usize| {
            format!("\u{2714} Test run with {tests} tests in 0 suites passed after 0.1 seconds.\n")
        };
        let crash = "T.swift:3: Fatal error: x\n";
        let (start, end) = (
            "\u{25C7} Test a() started.\n",
            "\u{2714} Test a() passed after 0.1 seconds.\n",
        );
        let printed = [
            "\u{25C7} Test foo started.\n",
            "\u{25C7} Test foo started.\n\u{2714} Test foo passed after 0.1 seconds.\n",
        ];
        // `swift test -q`
        let quiet = format!("{begins}{}", ended(13));
        assert_eq!(run(&quiet.repeat(2), true), ended(13).repeat(2));
        assert_eq!(
            run(&format!("{begins}{crash}{quiet}"), false),
            format!(
                "{crash}{}  a run of Swift Testing has no total\n",
                ended(13)
            )
        );
        for printed in printed {
            let raw = format!("{begins}{start}{printed}{end}{}", ended(1));
            assert_eq!(run(&raw, true), ended(1));
            // One that the test prints is not that of its run
            let raw = format!("{begins}{start}{printed}{}{crash}", ended(7));
            let out = run(&raw, false);
            assert!(out.contains("without a total; not finished: a()"), "{out}");
        }
        // XCTest
        let start = "Test Suite 'All tests' started at 2026-12-28 04:56:30.630.\nTest Case '-[M.T a]' started.\n";
        let end = "Test Case '-[M.T a]' passed (0.1 seconds).\n";
        let total = "Executed 1 test, with 0 failures (0 unexpected) in 0.1 (0.1) seconds\n";
        let whole =
            format!("{end}Test Suite 'All tests' passed at 2026-12-28 04:56:30.634.\n\t {total}");
        for printed in [
            "Test Case 'foo' started.\n",
            "Test Case 'foo' started.\nTest Case 'foo' passed (0.1 seconds).\n",
        ] {
            assert_eq!(run(&format!("{start}{printed}{whole}"), true), total);
            let out = run(&format!("{start}{printed}{crash}"), false);
            assert!(out.contains("; not finished: -[M.T a]"), "{out}");
        }
    }

    /// A line about a test that goes on is not its end.
    #[test]
    fn the_test_that_crashed_is_named_whatever_was_said_about_it() {
        let xctest = "Test Suite 'All tests' started at 2026-12-28 04:56:30.630.\nTest Case '-[M.T a]' started.\n";
        let testing = "\u{25C7} Test run started.\n\u{25C7} Test a() started.\n\u{25C7} Test b(_:) started.\n";
        for (began, line, named) in [
            (
                xctest,
                "/a.swift:3: Test Case '-[M.T a]' measured [Time, seconds] average: 0.000\n",
                "-[M.T a]",
            ),
            (
                testing,
                "\u{2718} Test a() recorded an issue at A.swift:1:1: Issue recorded: gave up after 5 tries\n",
                "a(), b(_:)",
            ),
            (
                testing,
                "\u{2718} Test b(_:) with 3 test cases failed after 0.1 seconds with 1 issue.\n",
                "a()",
            ),
        ] {
            let raw = format!("{began}{line}");
            let out = filtered(&mut SwiftFilter::new(true), &[(false, &raw)], false);
            assert!(out.starts_with(line), "{out}");
            assert!(
                out.ends_with(&format!("; not finished: {named}\n")),
                "{out}"
            );
        }
    }

    /// A crash without a message leaves only the start of a test as a clue, and Swift prints
    /// a message, a name or a mark as it is.
    #[test]
    fn what_tests_print_changes_no_total_and_loses_nothing() {
        let start = "Test Suite 'All tests' started at 2026-12-28 04:56:30.630.\nTest Suite 'B' started at 2026-12-28 04:56:30.630.\nTest Case '-[B a]' started.\n";
        let printed = "Test Suite 'All tests' passed at 2026-01-01 00:00:00.000.\n\t Executed 9 tests, with 0 failures (0 unexpected) in 0.1 (0.1) seconds\nTest Suite 'X' passed at 2026-01-01 00:00:00.000.\n\t Executed 1 test, with 0 failures (0 unexpected) in 0.1 (0.1) seconds\n";
        let message = "A.swift:4: error: -[B a] : XCTAssertEqual failed: (\"one\n\ntwo\") is not equal to (\"one\ntwo\")\n";
        let failed = "Test Case '-[B a]' failed (0.1 seconds).\n";
        let run = "\u{25C7} Test run started.\n";
        let ended = |tests: usize| {
            format!("\u{2714} Test run with {tests} tests in 0 suites passed after 0.1 seconds.\n")
        };
        let two = "\u{25C7} Test \"two\nlines\" started.\n";
        let named = "\u{25C7} Test \"tick `x` started.\" started.\n";
        let sf = "\u{1007C8}  Test run started.\n\u{1007C8}  Test a() started.\n\u{10065F}  Test s() skipped.\n[2/5] connecting\n\u{10105B}  Test a() passed after 0.1 seconds.\n\u{10105B}  Test run with 2 tests in 0 suites passed after 0.1 seconds.\n";
        let many: String = (0..9)
            .map(|n| format!("\u{25C7} Test t{n}() started.\n"))
            .collect();
        let no_total = "  1 XCTest test began in a run without a total";
        for (raw, expected) in [
            (format!("\n{start}{message}{failed}"), format!("{message}{failed}{no_total}\n")),
            (
                format!("{start}{printed}"),
                format!("{printed}{no_total}; not finished: -[B a]\n"),
            ),
            // A printed total ends no run, and leaves the real one to the next
            (
                format!("{run}\u{25C7} Test a() started.\n{}{run}{two}{}", ended(5), ended(1)),
                format!(
                    "{}{two}{}  1 Swift Testing test began in a run without a total; not finished: a()\n",
                    ended(5),
                    ended(1)
                ),
            ),
            (
                format!("{run}{two}{named}\u{2718} Test a() recorded an issue: b() started.\n{}", ended(2)),
                format!("{two}\u{2718} Test a() recorded an issue: b() started.\n{}", ended(2)),
            ),
            (
                format!("{run}{two}{named}"),
                format!("{two}  2 Swift Testing tests began in a run without a total; not finished: \"tick `x` started.\"\n"),
            ),
            (
                sf.to_string(),
                "\u{10065F}  Test s() skipped.\n[2/5] connecting\n\u{10105B}  Test run with 2 tests in 0 suites passed after 0.1 seconds.\n".to_string(),
            ),
            (
                format!("{run}{many}\u{2718} Test t0() failed after 0.1 seconds with 1 issue.\n\u{279C} Test t1() was cancelled after 0.1 seconds: \"no\"\n"),
                "\u{2718} Test t0() failed after 0.1 seconds with 1 issue.\n\u{279C} Test t1() was cancelled after 0.1 seconds: \"no\"\n  9 Swift Testing tests began in a run without a total; not finished: t2(), t3(), t4(), t5(), t6() and 2 more\n".to_string(),
            ),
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

    /// With `--parallel -v`, SwiftPM prints an empty line after the run of each test.
    #[test]
    fn an_empty_line_is_hidden_only_after_the_total_of_a_run() {
        let log = |printed: &str| {
            format!(
                "Test Suite 'Selected tests' started at 2026-12-28 04:56:30.630.\nTest Suite 'T' started at 2026-12-28 04:56:30.630.\nTest Case '-[M.T a]' started.\n{printed}Test Case '-[M.T a]' passed (0.1 seconds).\nTest Suite 'T' passed at 2026-12-28 04:56:30.634.\n\t Executed 1 test, with 0 failures (0 unexpected) in 0.1 (0.1) seconds\n{printed}Test Suite 'Selected tests' passed at 2026-12-28 04:56:30.634.\n\t Executed 1 test, with 0 failures (0 unexpected) in 0.1 (0.1) seconds\n\n"
            )
        };
        let total = "Executed 1 test, with 0 failures (0 unexpected) in 0.1 (0.1) seconds\n";
        // What a test wrote to stdout can come after the run, as it is held until the end
        let raw = log("") + &log("\none\n\ntwo\n") + "late\n\n\nlater\n";
        assert_eq!(
            filtered(&mut SwiftFilter::new(true), &[(false, &raw)], true),
            format!("\none\n\ntwo\n\none\n\ntwo\nlate\n\n\nlater\n{total}{total}")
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
