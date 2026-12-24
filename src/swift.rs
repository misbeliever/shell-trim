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
    passed: usize,
    xctest_summary: Option<String>,
}

impl SwiftFilter {
    fn new(test: bool) -> Self {
        Self {
            test,
            ..Self::default()
        }
    }
}

impl Filter for SwiftFilter {
    fn line(&mut self, _stderr: bool, line: &str) -> Keep {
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
            if trimmed.starts_with("✔ Test run with ") {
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
                self.passed += usize::from(trimmed.starts_with("✔ Test "));
                return Keep::Hide;
            }
            // XCTest: every suite reports `Executed`; the last one is the total
            if trimmed.starts_with("Executed ")
                && (trimmed.contains(" test, with ") || trimmed.contains(" tests, with "))
            {
                self.xctest_summary = Some(trimmed.to_string());
                return Keep::Progress;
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
        let noise = progress || resolving || margin && self.test && complete;
        if noise { Keep::Progress } else { Keep::Show }
    }

    fn summary(&mut self, success: bool, shown_stdout: bool) -> Option<String> {
        if let Some(total) = self.xctest_summary.take() {
            return Some(format!("{total}\n"));
        }
        if !self.test || !success || shown_stdout {
            return None;
        }
        Some(if self.passed > 0 {
            format!("All {} tests passed.\n", self.passed)
        } else {
            "Tests passed.\n".to_string()
        })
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
Test Suite 'All tests' started at 2026-11-26
Test Case '-[FooTests testOne]' started.
Test Case '-[FooTests testOne]' passed (0.001 seconds).
Test Case '-[FooTests testTwo]' started.
Sources/Tests.swift:42: error: -[FooTests testTwo] : XCTAssertEqual failed: (\"1\") is not equal to (\"2\")
Test Case '-[FooTests testTwo]' failed (0.003 seconds).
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
                    theirs.to_string()
                } else {
                    format!("{test_progress}{theirs}")
                };
                assert_eq!(shown, expected, "test={test} stderr={stderr}");
            }
        }
    }
}
