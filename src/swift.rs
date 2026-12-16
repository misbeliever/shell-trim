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

fn is_build_noise(trimmed: &str) -> bool {
    if trimmed.is_empty() {
        return true;
    }
    // SwiftPM progress lines: `[12/54] Compiling ...`, `[27 / 50] Demo`, `[Planning ...]`
    if let Some((inside, _)) = trimmed.strip_prefix('[').and_then(|r| r.split_once(']')) {
        let number = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
        let ratio = inside
            .split_once('/')
            .is_some_and(|(done, all)| number(done.trim()) && number(all.trim()));
        if ratio || inside.starts_with("Planning ") || inside.starts_with("Pre-planning ") {
            return true;
        }
    }
    trimmed.starts_with("Building for ")
        || trimmed.starts_with("Planning build")
        || trimmed.starts_with("Compiling ")
        || trimmed.starts_with("Linking ")
        || trimmed.starts_with("Emitting module ")
        || trimmed.starts_with("Write swift-version-")
        || trimmed.starts_with("Write auxiliary file ")
        || trimmed.starts_with("Copy ")
        || trimmed.starts_with("Merging module ")
        || trimmed.starts_with("Wrapping AST ")
        || trimmed.starts_with("Fetching ")
        || trimmed.starts_with("Computed ")
        || trimmed.starts_with("Creating working copy ")
        || trimmed.starts_with("Working copy of ")
}

/// Hides SwiftPM's progress and, for `swift test`, the lines of passing tests.
/// Anything unfamiliar is shown: it may be all a stalled run says.
#[derive(Default)]
struct SwiftFilter {
    test: bool,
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
            // Swift Testing: `◇ Test ... started`, `✔ Test ... passed`, `✔ Test run with ...`
            if trimmed.starts_with("✔ Test run with ") {
                return Keep::Show;
            }
            if trimmed.starts_with("◇ ") {
                return Keep::Progress;
            }
            if trimmed.starts_with("✔ ") {
                self.passed += usize::from(trimmed.starts_with("✔ Test "));
                return Keep::Hide;
            }
            // XCTest: every suite reports `Executed`; the last one is the total
            if trimmed.starts_with("Executed ") && trimmed.contains("test") {
                self.xctest_summary = Some(trimmed.to_string());
                return Keep::Progress;
            }
            if trimmed.starts_with("Test Suite '") {
                return Keep::Hide;
            }
            if trimmed.starts_with("Test Case '") {
                if trimmed.contains(" passed ") {
                    self.passed += 1;
                    return Keep::Hide;
                }
                if trimmed.contains(" started.") {
                    return Keep::Progress;
                }
            }
        }
        // Progress starts at the margin; indented text belongs to a diagnostic
        let noise = !line.starts_with(char::is_whitespace)
            && (is_build_noise(trimmed) || self.test && trimmed.starts_with("Build complete!"));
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
        let input = format!("Compiling Regular.swift\n{warnings}[2/2] Linking Demo\n");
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
}
