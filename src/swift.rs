use std::collections::{HashMap, VecDeque};
use std::process::{Command, ExitCode};

use crate::cargo_cmd::uncolored;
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
                | "list"
                | "list-tests"
                | "--print-manifest-job-graph"
                | "--print-pif-manifest-graph"
                | "--help"
                | "-h"
                | "--version"
        )
    })
}

/// What follows `[12/54]` in SwiftPM's older build system.
const NATIVE_STEPS: &[&str] = &[
    " Applying ",
    " Archiving ",
    " Compiling ",
    " Copying ",
    " Emitting module ",
    " Linking ",
    " Merging module ",
    " Planning build",
    " Wrapping AST ",
    " Write ",
];

/// Whether `[12/54]` has only numbers around `slash`.
fn is_ratio(inside: &str, slash: &str) -> bool {
    let number = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
    inside
        .split_once(slash)
        .is_some_and(|(done, all)| number(done) && number(all))
}

/// SwiftPM's own progress, as it lays it out. A build plugin can number its steps as well,
/// or start a line with the same word: anything else is shown.
fn is_build_noise(line: &str) -> bool {
    let Some((inside, rest)) = line.strip_prefix('[').and_then(|r| r.split_once(']')) else {
        return matches!(
            line,
            "Planning build" | "Building for debugging..." | "Building for production..."
        );
    };
    // `[27 / 50]` or `[27 / 50] Demo`, with thin spaces around the slash
    let step = inside.strip_prefix("Pre-planning ").unwrap_or(inside);
    if is_ratio(step, "\u{2009}/\u{2009}") {
        return rest.is_empty() || rest.strip_prefix(' ').is_some_and(|t| !t.contains(' '));
    }
    let named = matches!(
        inside,
        "Starting"
            | "Computing dependencies"
            | "Constructing description"
            | "Planning deferred tasks"
            | "Using on-disk description"
    );
    named && rest.is_empty()
        || is_ratio(inside, "/") && NATIVE_STEPS.iter().any(|step| rest.starts_with(step))
}

/// `[3/11] Testing DemoTests.T/testA`, with which `--parallel` names each XCTest test once
/// it is done.
fn is_parallel_step(line: &str) -> bool {
    line.strip_prefix('[')
        .and_then(|rest| rest.split_once("] Testing "))
        .is_some_and(|(inside, test)| {
            is_ratio(inside, "/") && test.contains('/') && !test.contains(' ')
        })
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
        rest.strip_prefix('(').is_some_and(starts_with_digit) && rest.ends_with(')')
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

fn starts_with_digit(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_digit())
}

/// The marks of Swift Testing: the usual one, then that of Apple's SF Symbols font, which it
/// uses where the font is installed.
const STARTED: [char; 2] = ['\u{25C7}', '\u{1007C8}'];
const PASSED: [char; 2] = ['\u{2714}', '\u{10105B}'];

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
    /// The last `[3/11] Testing …` of `--parallel`, which prints no total
    parallel: String,
    /// An XCTest suite has just ended, so its total comes next. `true` for the outermost
    /// one, whose total is that of the run
    total_next: Option<bool>,
    /// The hidden lines of the test run that goes on. Its total stands for them; a test that
    /// ends its whole program leaves none, and those of tests that did not end are shown
    run: Vec<String>,
    /// How often a test or suite of each name has ended in that run
    ended: HashMap<String, usize>,
    /// The last hidden lines of the build, for one that fails and does not say why
    held: VecDeque<String>,
    explained: bool,
    /// An error in a line of a file was shown since the last failed command
    located: bool,
    /// The line before said that the compiler's command follows
    command_next: bool,
}

const HELD: usize = 5;

impl SwiftFilter {
    fn new(test: bool) -> Self {
        Self {
            test,
            ..Self::default()
        }
    }

    /// How to hide a line that the total of its run stands for, `None` for any other. SwiftPM
    /// runs one test program after another, so two runs do not mix.
    fn passing(&mut self, line: &str) -> Option<Keep> {
        // `◇ Test f() started.` Two spaces follow an SF Symbol
        if let Some((mark, event)) = line.split_once(' ')
            && let Ok(mark) = mark.parse::<char>()
            && let event = event.strip_prefix(' ').unwrap_or(event)
            && (event.starts_with("Test ") || event.starts_with("Suite "))
        {
            // `✔ Test run with 4 tests in 1 suite passed after 0.001 seconds.`
            let total = event.strip_prefix("Test run with ");
            if total.is_some_and(|total| starts_with_digit(total) && total.contains(" after ")) {
                self.run.clear();
                self.ended.clear();
                return None;
            }
            if STARTED.contains(&mark) && event.ends_with(" started.") {
                return Some(Keep::Progress);
            }
            // `✔ Test f() passed after 0.001 seconds.`
            let (_, took) = event.rsplit_once(" passed after ")?;
            let took = took.strip_suffix(" seconds.")?.parse::<f64>();
            return (PASSED.contains(&mark) && took.is_ok()).then_some(Keep::Hide);
        }
        // `Test Suite 'T' started at 2026-12-24 17:41:35.581.`
        if let Some(suite) = line.strip_prefix("Test Suite '") {
            let (name, event) = suite.rsplit_once("' ")?;
            let (event, _) = event
                .split_once(" at ")
                .filter(|(_, date)| starts_with_digit(date))?;
            if matches!(event, "passed" | "failed") {
                self.total_next = Some(matches!(name, "All tests" | "Selected tests"));
            }
            return matches!(event, "started" | "passed").then_some(Keep::Hide);
        }
        // `Test Case '-[T testA]' passed (0.001 seconds).` and `started.`; on Linux
        // `Test Case 'T.testA' passed (0.001 seconds)` and `started at <date>`
        if let Some(case) = line.strip_prefix("Test Case '") {
            let (_, event) = case.rsplit_once("' ")?;
            let digit_after = |text| event.strip_prefix(text).is_some_and(starts_with_digit);
            if event == "started." || digit_after("started at ") {
                return Some(Keep::Progress);
            }
            let took = event.trim_end_matches('.').ends_with(" seconds)");
            return (digit_after("passed (") && took).then_some(Keep::Hide);
        }
        // `Executed 4 tests, with 0 failures (0 unexpected) in 0.001 (0.002) seconds`. Only
        // right after the end of a suite: a test can print such a line too
        let total = line.trim_start().strip_prefix("Executed ")?;
        if !starts_with_digit(total)
            || !total.contains(" unexpected) in ")
            || !total.ends_with(" seconds")
        {
            return None;
        }
        if self.total_next.take()? {
            self.run.clear();
            self.ended.clear();
            return None;
        }
        Some(Keep::Progress)
    }

    /// The hidden lines that no total counts so far, as after a crash. Of many, only those
    /// of tests that did not end.
    fn unfinished(&mut self) -> String {
        let run = std::mem::take(&mut self.run);
        let mut ended = std::mem::take(&mut self.ended);
        if run.len() <= 10 {
            return run.concat();
        }
        let mut left: Vec<(&str, &str)> = Vec::new();
        for line in &run {
            if let Some((test, false)) = event(line.trim_end()) {
                match ended.get_mut(test) {
                    Some(count @ 1..) => *count -= 1,
                    _ => left.push((test, line)),
                }
            }
        }
        // Swift does not say when `Test case passing 1 argument x → 1 to f(x:)` ends: with
        // its test
        let is_case = |test: &str| test.starts_with("Test case passing ");
        let open: Vec<String> = left
            .iter()
            .filter(|(test, _)| !is_case(test))
            .filter_map(|(test, _)| Some(format!(" to {}", test.strip_prefix("Test ")?)))
            .collect();
        left.retain(|(test, _)| !is_case(test) || open.iter().any(|open| test.ends_with(open)));
        let shown: String = left.iter().map(|(_, line)| *line).collect();
        format!(
            "[trm: {} lines of tests that ended omitted, no total so far counts them — use --raw for all]\n{}",
            run.len() - left.len(),
            shown
        )
    }

    /// Keeps a hidden line of the build in case nothing else tells why it failed.
    fn hold(&mut self, line: &str) {
        if self.held.len() == HELD {
            self.held.pop_front();
        }
        self.held.push_back(line.to_string());
    }

    fn judge(&mut self, line: &str) -> Keep {
        if self.test {
            // What a test printed last can stand before it
            let begins = [
                "Test Suite 'All tests' started at ",
                "Test Suite 'Selected tests' started at ",
                "Test run started.",
            ];
            if begins.iter().any(|begin| line.contains(begin)) {
                self.testing = true;
                let before = self.unfinished();
                if !before.is_empty() {
                    return Keep::ShowAfter(before);
                }
            }
            if let Some((test, true)) = event(line) {
                *self.ended.entry(test.to_string()).or_default() += 1;
            }
        }
        if crate::stream::diagnostic(line) {
            return Keep::Show;
        }
        if self.test
            && let Some(keep) = self.passing(line)
        {
            self.run.push(format!("{line}\n"));
            return keep;
        }
        if self.testing {
            return Keep::Show;
        }
        if self.test && is_parallel_step(line) {
            self.parallel = format!("{line}\n");
            return Keep::Progress;
        }
        // `Build complete! (2.52 sec)`
        let complete = line == "Build complete!"
            || line
                .strip_prefix("Build complete! (")
                .is_some_and(|rest| rest.ends_with(')'));
        let progress = is_build_noise(line);
        self.building |= progress;
        let resolving = !self.building && is_resolution_line(line);
        if !(progress || resolving || self.test && complete) {
            return Keep::Show;
        }
        self.hold(line);
        Keep::Progress
    }
}

impl Filter for SwiftFilter {
    fn line(&mut self, _stderr: bool, line: &str) -> Keep {
        // The compiler's whole command, 6 KB or more, says nothing about the error before it
        let failed_command = std::mem::take(&mut self.command_next);
        let command = line.contains("/swift-frontend -frontend ")
            || line.trim_start().starts_with("builtin-SwiftDriver -- ");
        if failed_command && command {
            if std::mem::take(&mut self.located) {
                return Keep::Instead(format!(
                    "[trm: {} characters omitted — use --raw for all]\n",
                    line.chars().count()
                ));
            }
            return Keep::Show;
        }
        self.command_next = line == "Failed frontend command:"
            || (line.starts_with("error: SwiftDriver ") && line.contains(" Command line: "));
        self.located |= line.contains(".swift:") && {
            let line = uncolored(line);
            // The second form is that of an error found before compiling, as a missing `}`
            line.contains(": error: ") || line.starts_with("error: ")
        };
        let keep = self.judge(line);
        self.explained |=
            matches!(keep, Keep::Show) && line.to_ascii_lowercase().contains("error:");
        keep
    }

    fn summary(&mut self, success: bool) -> Option<String> {
        let mut summary = self.unfinished() + &self.parallel;
        // A build tool can fail without a reason, or with one that looked like progress
        if !success && !self.testing && !self.explained && !self.held.is_empty() {
            summary.push_str("[trm: last hidden lines:]\n");
            for line in &self.held {
                summary.push_str(&format!("{line}\n"));
            }
        }
        (!summary.is_empty()).then_some(summary)
    }
}

/// The test or suite of a line that says that it started, or that it ended (`true`).
fn event(line: &str) -> Option<(&str, bool)> {
    // `Test Case '-[T testA]' skipped (0.001 seconds).`, `Test Suite 'T' failed at <date>`.
    // What a test printed last can stand before it
    let mut kinds = ["Test Case '", "Test Suite '"].iter();
    if let Some(at) = kinds.find_map(|kind| line.find(kind)) {
        let (test, event) = line[at..].rsplit_once("' ")?;
        let ended = ["passed", "failed", "skipped"]
            .iter()
            .any(|end| event.starts_with(end));
        return (ended || event.starts_with("started")).then_some((test, ended));
    }
    // `◇ Test f(x:) started.`, `✔ Test f(x:) with 3 test cases passed after 0.001 seconds.`
    let event = line.split_once(' ')?.1.trim_start();
    if !event.starts_with("Test ") && !event.starts_with("Suite ") {
        return None;
    }
    if let Some(test) = event.strip_suffix(" started.") {
        return Some((test, false));
    }
    let ends = [" passed after ", " failed after ", " was cancelled after "];
    let test = &event[..ends.iter().filter_map(|end| event.rfind(end)).max()?];
    let cases = |(_, cases): &(&str, &str)| {
        let count = cases
            .strip_suffix('s')
            .unwrap_or(cases)
            .strip_suffix(" test case");
        count.is_some_and(|count| count.parse::<usize>().is_ok())
    };
    let test = test
        .rsplit_once(" with ")
        .filter(cases)
        .map_or(test, |(test, _)| test);
    Some((test, true))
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
    fn a_failed_compiler_command_is_left_out_after_its_error() {
        let command = format!(
            "/usr/bin/swift-frontend -frontend -c{}",
            " -I /a".repeat(900)
        );
        let error =
            "/p/Bad.swift:1:28: \x1b[1;31merror: \x1b[1;39mcannot find 'x' in scope\x1b[0;0m\n";
        let failed = format!("Failed frontend command:\n{command}\n");
        let notice = format!(
            "Failed frontend command:\n[trm: {} characters omitted — use --raw for all]\n",
            command.len()
        );
        for test in [false, true] {
            let run = |raw: &str| filtered(&mut SwiftFilter::new(test), &[(false, raw)], false);
            let end = "error: Build failed\n";
            assert_eq!(
                run(&format!("{error}{failed}{end}")),
                format!("{error}{notice}{end}")
            );
            // After a crash of the compiler the command is what a report needs, and it stays
            // if an earlier one had an error
            let crash = "error: compile command failed due to signal 6\n";
            for raw in [
                format!("{crash}{failed}{end}"),
                format!("{failed}{error}"),
                format!("{error}Failed frontend command:\nsomething else\n{command}\n"),
            ] {
                assert_eq!(run(&raw), raw);
            }
            assert_eq!(
                run(&format!("{error}{failed}{crash}{failed}")),
                format!("{error}{notice}{crash}{failed}")
            );
            // A missing `}` or module fails before that, in a step with another command
            let error = "error: /p/Bad.swift:3:1 expected '}' at end of brace statement\n";
            let step = "error: SwiftDriver App normal arm64 com.apple.xcode.tools.swift.compiler \
                        failed with a nonzero exit code. Command line:     cd /p\n";
            let command = format!(
                "    builtin-SwiftDriver -- /usr/bin/swiftc{}\n",
                " -I /a".repeat(900)
            );
            let notice = format!(
                "[trm: {} characters omitted — use --raw for all]\n",
                command.len() - 1
            );
            assert_eq!(
                run(&format!("{error}{step}{command}{end}")),
                format!("{error}{step}{notice}{end}")
            );
            let unexplained = format!("{step}{command}{end}");
            assert_eq!(run(&unexplained), unexplained);
        }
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
[1\u{2009}/\u{2009}5]
[27\u{2009}/\u{2009}50]
[40\u{2009}/\u{2009}55] Demo
[Pre-planning 1\u{2009}/\u{2009}66]
[Planning deferred tasks]
[Computing dependencies]
[Constructing description]
[Using on-disk description]
[Starting]
";
        // The last ones are what a build plugin printed
        let kept = "[error] not progress\n[a / b]\n[Starting] the server\n[2/3] schema has no field id\n[1/3] Generating models\nBuilding for iOS...\n[1 / 4] codegen: schema.json line 12 is broken\n[1\u{2009}/\u{2009}3] two words\n[Planning tables] dropped table users\n[2/3] Testing database connection\n\n  a  b\n\n";
        let pieces = [(false, progress), (false, kept)];
        for test in [false, true] {
            assert_eq!(filtered(&mut SwiftFilter::new(test), &pieces, true), kept);
        }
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
        assert_eq!(run(true, &format!("{steps}{failed}"), false), failed);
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
Test Case 'DemoTests.testLinux' started at 2026-12-24 17:41:35.583
Test Case 'DemoTests.testLinux' passed (0.001 seconds)
Test Suite 'T' passed at 2026-12-24 17:41:35.664.
\t Executed 2 tests, with 0 failures (0 unexpected) in 0.002 (0.002) seconds
Test Suite 'All tests' passed at 2026-12-24 17:41:35.664.
";
        let total =
            "\t Executed 2 tests, with 0 failures (0 unexpected) in 0.002 (0.003) seconds\n";
        let testing = "\
\u{25C7} Test run started.
\u{25C7} Test example() started.
\u{2714} Test example() passed after 0.001 seconds.
\u{2714} Suite Things passed after 0.002 seconds.
\u{1007C8}  Test a() started.
\u{10105B}  Test a() passed after 0.1 seconds.
";
        let testing_total =
            "\u{2714} Test run with 2 tests in 1 suite passed after 0.003 seconds.\n";
        // What a build plugin or a test prints can start with the same words
        let theirs = "\
Fetching user 42 from fixture failed: timeout
Fetching https://example.com/foo.git failed: 403
Fetched https://example.com/a.git (not found, using the old copy)
Copy of config missing, falling back to defaults
Copy failed: resources/config.json not found
Computed checksum mismatch for artifact libfoo.zip
Compiling the fixture database
Linking failed: undefined symbol _foo
Building for production failed
\u{2714} migrated 3 rows
\u{25C7} waiting for the server
\u{2714} Test server passed after 3 retries, warm-up took 9 seconds.
Test Suite 'Helpers' is not a real suite
Test Suite 'login' started at staging, 3 users missing
Test Case 'x' started at wrong port 81
Executed 5 tests, with 2 failures in my runner
Executed 5 tests, with 0 failures (0 unexpected) in 0.001 (0.001) seconds
";
        // Once the tests run, SwiftPM has built everything
        let late = "\
[2/5] Compiling a query
Build complete!
Building for debugging...
Updating /var/lib/app/cache.db
Fetching /api/v1/users/42

";
        let input = [
            progress,
            theirs,
            test_progress,
            total,
            testing,
            late,
            testing_total,
        ];
        for stderr in [false, true] {
            let pieces = input.map(|text| (stderr, text));
            assert_eq!(
                filtered(&mut SwiftFilter::new(true), &pieces, true),
                [theirs, total, late, testing_total].concat()
            );
            assert_eq!(
                filtered(&mut SwiftFilter::new(false), &pieces[..5], true),
                [theirs, test_progress, total, testing].concat()
            );
        }
    }

    /// Output of `swift test` 6.4: a run per target and framework, one after another, each
    /// with its own total. A crash or `exit()` leaves none.
    #[test]
    fn after_a_crash_the_tests_that_did_not_finish_are_named() {
        let suite = |name: &str, event: &str| {
            format!("Test Suite '{name}' {event} at 2026-12-28 04:56:30.630.\n")
        };
        let case = |i: usize| {
            format!(
                "Test Case '-[D.A t{i}]' started.\nTest Case '-[D.A t{i}]' passed (0.001 seconds).\n"
            )
        };
        let cases: String = (0..200).map(case).collect();
        let began = [suite("All tests", "started"), suite("A", "started")].concat();
        let last = "Test Case '-[D.A boom]' started.\n";
        let crash = "D/A.swift:3: Fatal error: Index out of range\n";
        let notice = |n| {
            format!(
                "[trm: {n} lines of tests that ended omitted, no total so far counts them — use --raw for all]\n"
            )
        };
        let run = |raw: &str| filtered(&mut SwiftFilter::new(true), &[(false, raw)], false);
        // What is shown when it ends has ended as well
        let shown = [
            "Test Case '-[D.A skips]' started.\nD/A.swift:9: -[D.A skips] : Test skipped - later\nTest Case '-[D.A skips]' skipped (0.001 seconds).\n",
            "Test Case '-[D.A wrong]' started.\nD/A.swift:9: error: -[D.A wrong] : no\nprinted Test Case '-[D.A wrong]' failed (0.001 seconds).\n",
            &suite("Z", "started"),
            &suite("Z", "failed"),
        ]
        .concat();
        let (starts, ends): (Vec<&str>, Vec<&str>) = shown
            .split_inclusive('\n')
            .partition(|line| line.contains("started"));
        assert_eq!(
            run(&[&began, &cases, &shown, last, crash].concat()),
            [
                &ends.concat(),
                crash,
                &notice(400 + starts.len()),
                &began,
                last
            ]
            .concat()
        );
        assert_eq!(
            run(&[&began, &cases, last, crash].concat()),
            [crash, &notice(400), &began, last].concat()
        );
        // Two tests of the same name in different suites
        let testing: String = (0..100)
            .map(|i| format!("\u{25C7} Test a{i}() started.\n\u{2714} Test a{i}() passed after 0.001 seconds.\n"))
            .collect();
        let started = "\u{25C7} Test same() started.\n";
        let passed = "\u{2714} Test same() passed after 0.001 seconds.\n";
        assert_eq!(
            run(&[
                "\u{25C7} Test run started.\n",
                &testing,
                started,
                started,
                passed,
                crash
            ]
            .concat()),
            [crash, &notice(202), "\u{25C7} Test run started.\n", started].concat()
        );
    }

    /// The lines of a real run with Swift 6.4.
    #[test]
    fn swift_tests_that_ended_are_not_named_after_a_crash() {
        let begin = "\u{25C7} Test run started.\n\u{25C7} Suite \"All of it\" started.\n";
        let mut raw = begin.to_string();
        for name in ["p(x:)", "pfail(x:)"] {
            raw.push_str(&format!("\u{25C7} Test {name} started.\n"));
            for x in 1..=20 {
                raw.push_str(&format!(
                    "\u{25C7} Test case passing 1 argument x \u{2192} {x} to {name} started.\n"
                ));
            }
        }
        let shown = "\u{2718} Test pfail(x:) with 20 test cases failed after 0.001 seconds with 1 issue.\n\u{279C} Test off() skipped: \"later\"\n\u{2501} Test known() passed after 0.001 seconds with 1 known issue.\n";
        raw.push_str("\u{2714} Test p(x:) with 20 test cases passed after 0.001 seconds.\n");
        raw.push_str("\u{25C7} Test known() started.\n");
        raw.push_str(shown);
        let crash = "D/A.swift:3: Fatal error: Index out of range\n";
        let notice = "[trm: 44 lines of tests that ended omitted, no total so far counts them — use --raw for all]\n";
        // The name can say what ends other lines
        for name in [
            "\"returns nil when passed an empty array\"",
            "\"it passed after 3 tries\"",
            "boom()",
        ] {
            let last = format!("\u{25C7} Test {name} started.\n");
            assert_eq!(
                filtered(
                    &mut SwiftFilter::new(true),
                    &[(false, &[&raw, &last, crash].concat())],
                    false
                ),
                [shown, crash, notice, begin, &last].concat()
            );
        }
        // Which of its cases ended is not known, also if one of the same name has ended
        for name in ["last(x:)", "\"goes from a to b\"", "off(x:)"] {
            let ended = [
                "\u{25C7} Test off(x:) started.\n",
                "\u{2714} Test off(x:) with 1 test case passed after 0.001 seconds.\n",
            ]
            .concat();
            let crashed = format!(
                "\u{25C7} Test {name} started.\n\u{25C7} Test case passing 1 argument x \u{2192} \"a to b\" to {name} started.\n"
            );
            assert_eq!(
                filtered(
                    &mut SwiftFilter::new(true),
                    &[(false, &[&raw, &ended, &crashed, crash].concat())],
                    false
                ),
                [shown, crash, &notice.replace("44", "46"), begin, &crashed].concat()
            );
        }
        // Names that sound like the end of a line, and other ways to end
        let odd = "\u{25C7} Test \"copes with 3 test cases\" started.\n\u{2714} Test \"copes with 3 test cases\" passed after 0.001 seconds.\n\u{25C7} Test gone() started.\n";
        let cancelled = "\u{279C} Test gone() was cancelled after 0.001 seconds: \"not here\"\n";
        assert_eq!(
            filtered(
                &mut SwiftFilter::new(true),
                &[(false, &[&raw, odd, cancelled, crash].concat())],
                false
            ),
            [shown, cancelled, crash, &notice.replace("44", "47"), begin].concat()
        );
    }

    #[test]
    fn a_run_without_a_total_is_shown_as_it_was() {
        let begin = "Test Suite 'All tests' started at 2026-12-28 04:56:30.630.\n";
        let passed = "Test Suite 'A' started at 2026-12-28 04:56:30.630.\nTest Case '-[D.A a]' started.\nTest Case '-[D.A a]' passed (0.001 seconds).\nTest Suite 'A' passed at 2026-12-28 04:56:30.634.\n\t Executed 1 test, with 0 failures (0 unexpected) in 0.001 (0.001) seconds\n";
        let end = "Test Suite 'All tests' passed at 2026-12-28 04:56:30.634.\n";
        let total = "\t Executed 1 test, with 0 failures (0 unexpected) in 0.001 (0.002) seconds\n";
        let whole = [begin, passed, end, total].concat();
        let none = "\t Executed 0 tests, with 0 failures (0 unexpected) in 0.000 (0.001) seconds\n";
        let cut = [begin, passed, "Test Case '-[D.B b]' started.\n"].concat();
        let crash = "D/A.swift:3: Fatal error: boom\n";
        let testing = "\u{25C7} Test run started.\n";
        let tests = "\u{25C7} Test a() started.\n\u{25C7} Test b() started.\n\u{2714} Test a() passed after 0.001 seconds.\n";
        let ended =
            "\u{2718} Test run with 2 tests in 0 suites failed after 0.001 seconds with 1 issue.\n";
        for (raw, expected) in [
            // Each total stands where it came, also that of a target without a matching test
            (
                [begin, end, none, &whole, testing, tests, ended].concat(),
                [none, total, ended].concat(),
            ),
            ([&cut, crash].concat(), [crash, &cut].concat()),
            // The first line of the next run is shown as well
            (
                [&whole, &cut, crash, &whole].concat(),
                [total, crash, &cut, begin, total].concat(),
            ),
            (
                [&cut, crash, testing, tests, ended].concat(),
                [crash, &cut, testing, ended].concat(),
            ),
            (
                [testing, tests, crash, testing, tests, ended].concat(),
                [crash, testing, tests, testing, ended].concat(),
            ),
            // What a test printed last stands before it
            (
                [&cut, "..", &whole].concat(),
                [&cut, "..", begin, total].concat(),
            ),
            (begin.repeat(2), begin.repeat(2)),
            (
                whole.replace("All tests", "Selected tests"),
                total.to_string(),
            ),
        ] {
            let out = filtered(&mut SwiftFilter::new(true), &[(false, &raw)], false);
            assert_eq!(out, expected, "{raw}");
        }
    }

    /// `--parallel` names each XCTest test when it is done, and prints no total.
    #[test]
    fn the_last_step_of_a_parallel_run_is_shown() {
        let raw = "[4/5] Linking Demo\nBuild complete! (2.52 sec)\n[1/3] Testing D.T/testA\n[2/3] Testing D.T/testB\n[3/3] Testing D.T/testC\n";
        let none = "\u{2714} Test run with 0 tests in 0 suites passed after 0.001 seconds.\n";
        // What SwiftPM wrote to the other stream can arrive in between
        let pieces = [
            (false, raw),
            (true, "Build complete! (2.52 sec)\n"),
            (false, "\u{25C7} Test run started.\n"),
            (false, none),
        ];
        assert_eq!(
            filtered(&mut SwiftFilter::new(true), &pieces, true),
            format!("{none}[3/3] Testing D.T/testC\n")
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
