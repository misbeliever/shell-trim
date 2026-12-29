use std::borrow::Cow;
use std::collections::BTreeSet;
use std::process::{Command, ExitCode};

use crate::cli::ExecTrimOptions;
use crate::stream::{Filter, Keep};
use crate::wrap::{Mode, Tool};

/// The subcommands filtered as their output arrives, each stream on its own stream, so
/// with `2>&1` the lines keep the order cargo printed them in.
const STREAMED: &[&str] = &["test", "t", "build", "b", "check", "c", "clippy"];

/// The subcommand, which can follow `+toolchain` and options for every subcommand. `None`
/// after any other option: it may take a value, so what follows it is unknown.
pub(crate) fn subcommand(args: &[String]) -> Option<&str> {
    let mut words = args.iter().map(String::as_str);
    let first = words.clone().next()?;
    if first.starts_with('+') {
        words.next();
    }
    loop {
        match words.next()? {
            "--color" | "--config" | "-C" | "-Z" => {
                words.next()?;
            }
            "--quiet" | "--verbose" | "--frozen" | "--locked" | "--offline" => {}
            word if ["--color=", "--config=", "-C", "-Z"]
                .iter()
                .any(|option| word.starts_with(option)) => {}
            word if word.starts_with('-') => {
                let letters = &word[1..];
                if letters.is_empty() || !letters.bytes().all(|b| matches!(b, b'q' | b'v')) {
                    return None;
                }
            }
            word => return Some(word),
        }
    }
}

fn is_test(subcommand: Option<&str>) -> bool {
    matches!(subcommand, Some("test" | "t"))
}

/// Whether `cargo` with these arguments is filtered as its output arrives.
pub(crate) fn streams(args: &[String]) -> bool {
    subcommand(args).is_some_and(|sub| STREAMED.contains(&sub))
}

/// Whether `trm cargo` with these arguments leaves something out of the output.
pub(crate) fn filters(args: &[String]) -> bool {
    let subcommand = subcommand(args);
    if is_test(subcommand) {
        return !shows_test_output(args);
    }
    streams(args) || subcommand == Some("fmt") && args.iter().any(|arg| arg == "--check")
}

/// `cargo:test`, under which statistics count a command. Anything but a plain word is left
/// out: it can be an option that holds a token, or a path.
pub(crate) fn event_key(tool: &str, subcommand: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_');
    let word = !subcommand.starts_with('-') && subcommand.bytes().all(plain);
    format!("{tool}:{}", if word { subcommand } else { "other" })
}

pub fn run(opts: &ExecTrimOptions) -> Result<ExitCode, String> {
    let subcmd = subcommand(&opts.args);
    // Where both streams reach one reader, as in an agent's capture or after `2>&1`,
    // one pipe keeps the order cargo wrote them in
    let merged = streams(&opts.args) && crate::stream::same_destination();
    let mut command = Command::new("cargo");
    command.args(&opts.args);
    let tool = Tool {
        program: "cargo",
        command,
        opts,
        event: Some(("cargo", event_key("cargo", subcmd.unwrap_or("-")), "rust")),
    };
    if opts.raw || !filters(&opts.args) {
        return tool.passthrough();
    }
    if streams(&opts.args) {
        let mut filter = CargoFilter {
            merged,
            ..CargoFilter::from_args(&opts.args)
        };
        return tool.stream(&mut filter);
    }
    // Shortening whole diffs needs the complete output
    tool.run(Mode::Stdout, |output| {
        std::str::from_utf8(&output.stdout).ok().map(trim_cargo_fmt)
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
    // `1 crate` or `3 crates`, then more
    let counted = || {
        rest.split_once(' ').is_some_and(|(n, more)| {
            n.parse::<usize>().is_ok()
                && (more.starts_with("crate ") || more.starts_with("crates "))
        })
    };
    line.len() - text.len() + verb.len() == 12
        && match verb {
            "Compiling" | "Checking" | "Fresh" => versioned(),
            // A first build lists every crate that has a newer version. Any other change of
            // the lockfile is news
            "Adding" => {
                versioned()
                    && [" (available: ", " (requires Rust "]
                        .iter()
                        .any(|p| rest.contains(p))
            }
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
                rest.ends_with(" index")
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

/// Whether the tests are to print what they print: a line of theirs can look like one that
/// is left out.
fn shows_test_output(args: &[String]) -> bool {
    args.iter()
        .any(|a| matches!(a.as_str(), "--nocapture" | "--no-capture" | "--show-output"))
}

/// Whether `-v` is among Cargo's own arguments, alone or as in `-qv`.
fn is_verbose(args: &[String]) -> bool {
    args.iter().take_while(|arg| *arg != "--").any(|arg| {
        arg == "--verbose"
            || arg.strip_prefix('-').is_some_and(|letters| {
                // The letters after an option with a value are that value
                let mut own = letters.chars().take_while(|c| !"-pFjZC".contains(*c));
                own.any(|c| c == 'v')
            })
    })
}

/// Hides Cargo's progress and, for `cargo test`, the lines of passing and ignored tests that
/// a result counts and programs without a test to run. All else is shown as it arrives: it
/// may be all a stalled run says.
#[derive(Default)]
struct CargoFilter {
    test: bool,
    /// Both streams come through one pipe
    merged: bool,
    /// `-v` asks for the commands Cargo runs
    verbose: bool,
    /// In a failing build script's output, which Cargo prints indented under
    /// `--- stdout` and `--- stderr`
    in_build_output: bool,
    /// After `failures:`: what the failing tests printed can look like anything
    in_failures: bool,
    /// The lines of passing and ignored tests since `running N tests`, until the result
    held: Option<Vec<String>>,
    /// The last of them gives a reason, which can go on in the next line
    after_reason: bool,
    /// `running 0 tests` and the empty line after it, until the result
    empty: String,
    /// How many programs had no test to run, and how many tests a filter left out of them
    without_tests: (usize, usize),
    /// Empty lines follow the result of such a program
    after_empty: bool,
}

impl CargoFilter {
    fn from_args(args: &[String]) -> Self {
        Self {
            test: is_test(subcommand(args)),
            verbose: is_verbose(args),
            ..Self::default()
        }
    }

    /// The held lines in short if this is a result that counts at least as many tests: one
    /// line for each reason to ignore some.
    fn settle(&mut self, line: &str) -> String {
        let Some((held, (passed, ignored))) = self.held.as_ref().zip(counts(line)) else {
            return String::new();
        };
        let mut reasons: Vec<(String, usize)> = Vec::new();
        let mut with_ok = 0;
        for line in held {
            match verdict(uncolored(line).trim_end_matches('\n')) {
                Some(reason) if reason != "ok" => {
                    match reasons.iter_mut().find(|(known, _)| known == reason) {
                        Some((_, count)) => *count += 1,
                        None => reasons.push((reason.to_string(), 1)),
                    }
                }
                _ => with_ok += 1,
            }
        }
        if with_ok > passed || held.len() - with_ok > ignored {
            return String::new();
        }
        self.held = None;
        reasons
            .iter()
            .filter(|(reason, _)| !matches!(reason.trim_end(), "ignored" | "ignored,"))
            .map(|(reason, count)| format!("[trm: {count} {reason}]\n"))
            .collect()
    }

    /// The held lines that no result counts so far, as after a crash, or how many they are.
    fn unsettled(&mut self) -> String {
        match self.held.take().unwrap_or_default() {
            held if held.len() <= 10 => held.concat(),
            held => format!(
                "[trm: {} lines of passed or ignored tests omitted, no result so far counts them — use --raw for all]\n",
                held.len()
            ),
        }
    }

    /// Hides what a program without a test to run prints, unless something else comes with it.
    fn without_tests(&mut self, line: &str) -> bool {
        if line.is_empty() && self.after_empty {
            return true;
        }
        self.after_empty = false;
        if self.empty.is_empty() {
            let begins = line == "running 0 tests" && self.held.as_ref().is_none_or(Vec::is_empty);
            if begins {
                self.held = None;
                self.empty = format!("{line}\n");
            }
            return begins;
        }
        if line.is_empty() && self.empty.lines().count() == 1 {
            self.empty.push('\n');
            return true;
        }
        let nothing = "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; ";
        let filtered = line
            .strip_prefix(nothing)
            .and_then(|rest| rest.split_once(" filtered out")?.0.parse::<usize>().ok());
        if let Some(filtered) = filtered {
            self.empty.clear();
            self.without_tests.0 += 1;
            self.without_tests.1 += filtered;
            self.after_empty = true;
        }
        filtered.is_some()
    }
}

impl CargoFilter {
    fn judge(&mut self, stderr: bool, raw: &str) -> Keep {
        let line = &*uncolored(raw);
        let trimmed = line.trim();
        let from_cargo = stderr || self.merged;
        if from_cargo {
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
        // runs can write to stderr too
        let status = from_cargo && is_status_line(line) && !crate::stream::diagnostic(line);
        let in_failures = self.in_failures;
        if status && (trimmed.starts_with("Running ") || trimmed.starts_with("Doc-tests ")) {
            self.in_failures = false;
        }
        if in_failures && !stderr {
            // The line that names the next program is shown too: a test can have printed it
            return Keep::ShowAfter(self.settle(line));
        }
        if status {
            // `Finished` ends a build's output, but `cargo test` goes on to its tests
            let finished = !self.test && trimmed.starts_with("Finished ");
            // All that `-v` adds
            let asked =
                self.verbose && (trimmed.starts_with("Running `") || trimmed.starts_with("Fresh "));
            return if finished || asked {
                Keep::Show
            } else {
                Keep::Progress
            };
        }
        if stderr || !self.test {
            return Keep::Show;
        }
        let after_reason = std::mem::take(&mut self.after_reason);
        if self.without_tests(line) {
            return Keep::Hide;
        }
        if let Some(held) = &mut self.held
            && let Some(verdict) = verdict(line)
        {
            self.after_reason = verdict.starts_with("ignored, ");
            held.push(format!("{raw}\n"));
            return Keep::Hide;
        }
        self.in_failures = line == "failures:";
        let running = is_running(line);
        if !running && !line.starts_with("test result: ") {
            let goes_on = after_reason && !line.is_empty() && !line.starts_with("test ");
            let first = self.held.as_mut().and_then(|held| held.pop_if(|_| goes_on));
            return first.map_or(Keep::Show, Keep::ShowAfter);
        }
        let before = self.settle(line) + &self.unsettled();
        self.held = running.then(Vec::new);
        Keep::ShowAfter(before)
    }
}

impl Filter for CargoFilter {
    fn line(&mut self, stderr: bool, raw: &str) -> Keep {
        match self.judge(stderr, raw) {
            // Something else came before the result
            Keep::Show if !stderr => Keep::ShowAfter(std::mem::take(&mut self.empty)),
            Keep::ShowAfter(before) => Keep::ShowAfter(before + &std::mem::take(&mut self.empty)),
            keep => keep,
        }
    }

    fn merged(&self) -> bool {
        self.merged
    }

    fn summary(&mut self, _success: bool) -> Option<String> {
        let mut summary = std::mem::take(&mut self.empty) + &self.unsettled();
        let s = |count| if count == 1 { "" } else { "s" };
        if let (programs @ 1.., filtered) = self.without_tests {
            summary.push_str(&format!(
                "[trm: {programs} test program{} without a test to run omitted, {filtered} test{} filtered out]\n",
                s(programs),
                s(filtered)
            ));
        }
        (!summary.is_empty()).then_some(summary)
    }
}

/// The line without the codes that color it, as with `--color=always`: `ESC[…m`, and the
/// `ESC(B` that some terminals need as well.
pub(crate) fn uncolored(line: &str) -> Cow<'_, str> {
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

/// libtest's `running 3 tests`.
fn is_running(line: &str) -> bool {
    line.strip_prefix("running ")
        .and_then(|rest| rest.strip_suffix(" tests").or(rest.strip_suffix(" test")))
        .is_some_and(|tests| tests.parse::<usize>().is_ok())
}

/// The `ok`, `ignored` or `ignored, reason` of `test name ... ok`, with nothing between the
/// name and the verdict: that is what the test or a program it runs printed.
fn verdict(line: &str) -> Option<&str> {
    let (_, verdict) = line.strip_prefix("test ")?.split_once(" ... ")?;
    let known = matches!(verdict, "ok" | "ignored") || verdict.starts_with("ignored, ");
    known.then_some(verdict)
}

/// How many tests passed and were ignored, in a line like
/// `test result: ok. 3 passed; 0 failed; 1 ignored; …`.
fn counts(line: &str) -> Option<(usize, usize)> {
    let count = |of: &str| {
        let (before, _) = line.strip_prefix("test result: ")?.split_once(of)?;
        before.rsplit(' ').next()?.parse().ok()
    };
    Some((count(" passed;")?, count(" ignored;").unwrap_or(0)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::filtered;

    /// The filter for `cargo` with these arguments.
    fn filter(args: &str, merged: bool) -> CargoFilter {
        let args: Vec<String> = args.split(' ').map(str::to_string).collect();
        CargoFilter {
            merged,
            ..CargoFilter::from_args(&args)
        }
    }

    /// What `trm cargo test` prints for this, from two pipes and from one.
    fn tested(raw: &str, merged: bool) -> String {
        filtered(&mut filter("test", merged), &[(false, raw)], true)
    }

    fn omitted(lines: usize) -> String {
        format!(
            "[trm: {lines} lines of passed or ignored tests omitted, no result so far counts them — use --raw for all]\n"
        )
    }

    fn result(passed: usize) -> String {
        format!(
            "\ntest result: ok. {passed} passed; 0 failed; 0 ignored; 0 measured; 7 filtered out; finished in 0.01s\n\n"
        )
    }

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
        let out = filtered(&mut filter("build", false), &[(true, raw)], true);
        assert!(!out.contains("Compiling serde"));
        assert!(!out.contains("Checking trm"));
        assert!(out.contains("warning: unused variable"));
        assert!(out.contains("Finished `dev` profile"));
    }

    #[test]
    fn from_one_pipe_only_cargos_own_status_lines_are_progress() {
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
            filtered(&mut filter("test", true), &pieces, false),
            "warning: unused variable: `y`
Compiling is what this test prints
   Compiling payment details

running 2 tests
test tests::breaks ... FAILED

failures:

---- tests::breaks stdout ----
   Compiling a line this test prints
thread 'tests::breaks' panicked at src/lib.rs:4:9:

failures:
    tests::breaks

test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out
error: test failed, to rerun pass `--lib`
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
            // In the list of a first build
            "      Adding serde v1.0.219 (available: v1.0.220)",
            "      Adding serde v1.0.219 (requires Rust 1.90)",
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
            // Changed dependencies are news
            "    Updating serde v1.0.100 -> v1.0.200",
            " Downgrading serde v1.0.200 -> v1.0.100",
            "    Removing serde v1.0.100",
            "      Adding serde v1.0.219",
            "      Adding demo v0.1.0 (/w/demo)",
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
                let command = if test { "test" } else { "build" };
                let pieces = [(stderr, BUILD_SCRIPT_FAILURE)];
                let out = filtered(&mut filter(command, merged), &pieces, false);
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
            assert_eq!(
                filtered(&mut filter("build", merged), &[(stderr, raw)], false),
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
        let out = filtered(&mut filter("test", false), &[(true, stderr)], true);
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
    fn only_passing_tests_that_a_result_counts_are_left_out() {
        let ok = "test a ... ok\ntest src/lib.rs - f (line 3) - compile ... ok\n";
        let colored = "test c ... \x1b[32mok\x1b[m\n";
        let ignored = "test d ... ignored, needs network\n";
        let counted = result(3).replace("0 ignored", "1 ignored");
        let kept = "test e ... bench:         300 ns/iter (+/- 24)
test f ... 3 rows lost, retrying... ok
test g ... ok <0.001s>
printed by a test

..i 3/9
";
        let after = "test tests/ui/a.rs ... ok\n";
        for merged in [false, true] {
            let out = tested(
                &format!(
                    "{after}\nrunning 8 tests\n{ok}{ignored}{kept}{colored}{counted}{after}\nrunning 0 tests\n{}",
                    result(0)
                ),
                merged,
            );
            let shown = format!(
                "{after}\nrunning 8 tests\n{kept}\n[trm: 1 ignored, needs network]\n{}{after}\n[trm: 1 test program without a test to run omitted, 7 tests filtered out]\n",
                counted.trim_start()
            );
            assert_eq!(out, shown);
        }
    }

    #[test]
    fn ignored_tests_take_one_line_for_each_reason() {
        let raw = "running 6 tests
test net1 ... ignored, needs network
test net2 ... \x1b[33mignored, needs network\x1b[m
test plain ... ignored
test slow ... ignored, takes a minute
test a ... ok
test b ... FAILED
";
        let end = "\ntest result: FAILED. 1 passed; 1 failed; 4 ignored; 0 measured; 0 filtered out; finished in 0.01s\n";
        let grouped = "\n[trm: 2 ignored, needs network]\n[trm: 1 ignored, takes a minute]\n";
        for merged in [false, true] {
            assert_eq!(
                tested(&format!("{raw}{end}"), merged),
                format!(
                    "running 6 tests\ntest b ... FAILED\n{grouped}{}",
                    end.trim_start()
                )
            );
            // No result, or one that counts fewer: a test printed such a line
            assert_eq!(
                tested(raw, merged),
                raw.replace("test b ... FAILED\n", "")
                    .replacen('\n', "\ntest b ... FAILED\n", 1)
            );
            let fewer = end.replace("4 ignored", "3 ignored");
            let out = tested(&format!("{raw}{fewer}"), merged);
            assert!(
                out.contains("test net1 ... ignored, needs network\n"),
                "{out}"
            );
        }
    }

    #[test]
    fn after_a_crash_many_passed_tests_are_only_counted() {
        let tests: String = (0..400).map(|i| format!("test t{i} ... ok\n")).collect();
        let crash = "error: test failed, to rerun pass `--lib`\n";
        let notice = &omitted(400);
        for merged in [false, true] {
            assert_eq!(
                tested(&format!("running 401 tests\n{tests}{crash}"), merged),
                format!("running 401 tests\n{crash}{notice}")
            );
        }
    }

    /// As in a test with `trybuild`, or one that starts its own program again.
    #[test]
    fn many_lines_that_no_result_counts_yet_are_not_called_a_crash() {
        let lines = |count: usize| -> String {
            (0..count)
                .map(|i| format!("test ui/{i}.rs ... ok\n"))
                .collect()
        };
        for merged in [false, true] {
            let printed = format!("running 1 test\n{}{}", lines(13), result(1));
            assert_eq!(
                tested(&printed, merged),
                format!(
                    "running 1 test\n\n{}{}",
                    omitted(13),
                    result(1).trim_start()
                )
            );
            let inner = format!("running 1 test\n{}", result(1));
            let again = format!("running 32 tests\n{}{inner}{}", lines(30), result(32));
            assert_eq!(
                tested(&again, merged),
                format!("running 32 tests\n{}{inner}{}", omitted(30), result(32))
            );
        }
    }

    #[test]
    fn a_reason_that_is_empty_or_has_several_lines_is_kept_right() {
        let tests: String = (0..12).map(|i| format!("test t{i} ... ok\n")).collect();
        let several = "test c ... ignored, needs a server:\n  docker run redis\n  then rerun\n";
        let end = |ignored| result(12).replace("0 ignored", &format!("{ignored} ignored"));
        for merged in [false, true] {
            let raw = format!("running 13 tests\ntest b ... ignored, \n{tests}{}", end(1));
            assert_eq!(
                tested(&raw, merged),
                format!("running 13 tests\n{}", end(1))
            );
            let raw = format!("running 13 tests\n{several}{tests}{}", end(1));
            assert_eq!(
                tested(&raw, merged),
                format!("running 13 tests\n{several}{}", end(1))
            );
        }
    }

    #[test]
    fn programs_without_a_test_to_run_are_counted() {
        let ran = format!("\nrunning 1 test\n{}", result(1));
        let empty = |filtered| {
            format!(
                "\nrunning 0 tests\n{}",
                result(0).replace("7 filtered", &format!("{filtered} filtered"))
            )
        };
        for merged in [false, true] {
            let raw = [
                empty(4),
                ran.replace("test\n", "test\ntest a ... ok\n"),
                empty(12),
                empty(0),
            ]
            .concat();
            let out = tested(&raw, merged);
            assert_eq!(
                out.trim_start(),
                format!(
                    "{}\n[trm: 3 test programs without a test to run omitted, 16 tests filtered out]\n",
                    ran.trim_start()
                )
            );
            // Not when anything else is printed
            let failed = "\nrunning 0 tests\nthread 'main' panicked\n";
            assert_eq!(tested(failed, merged), failed);
            assert_eq!(tested("\nrunning 0 tests\n", merged), "\nrunning 0 tests\n");
        }
    }

    #[test]
    fn passing_tests_that_no_result_counts_are_shown() {
        let ok = "test a ... \x1b[32mok\x1b[m\ntest b ... ok\n";
        let done = &format!("running 2 tests\n{}", result(2));
        let all = &format!("running 2 tests\n{ok}{}", result(2));
        for (raw, expected) in [
            // The program was cut off, alone and before the next one
            (
                format!("running 3 tests\n{ok}error: test failed\n"),
                format!("running 3 tests\nerror: test failed\n{ok}"),
            ),
            (
                format!("running 3 tests\n{ok}error: test failed\n{all}"),
                format!("running 3 tests\nerror: test failed\n{ok}{done}"),
            ),
            // A test printed one of the lines, or another result
            (
                format!("running 1 test\n{ok}{}", result(1)),
                format!("running 1 test\n\n{ok}{}", result(1).trim_start()),
            ),
            (
                format!("running 2 tests\n{ok}test result: bogus\n{}", result(2)),
                format!("running 2 tests\n{ok}test result: bogus\n{}", result(2)),
            ),
            // A test started another run
            (
                format!("running 2 tests\n{ok}{all}"),
                format!("running 2 tests\n{ok}{done}"),
            ),
        ] {
            for merged in [false, true] {
                assert_eq!(tested(&raw, merged), expected, "{raw}");
            }
        }
    }

    /// With two pipes, Cargo names the next program on stderr.
    #[test]
    fn passing_tests_after_a_failed_program_are_left_out_again() {
        let failed = "running 1 test\ntest a ... FAILED\n\nfailures:\n\n---- a stdout ----\ntest x ... ok\n\nfailures:\n    a\n";
        let next = "     Running tests/b.rs (target/debug/deps/b-1)\n";
        let passed = format!("running 1 test\ntest b ... ok\n{}", result(1));
        for merged in [false, true] {
            let pieces = [(false, failed), (!merged, next), (false, passed.as_str())];
            let out = filtered(&mut filter("test", merged), &pieces, false);
            assert!(out.starts_with(failed), "{out}");
            assert!(
                out.ends_with(&format!("running 1 test\n{}", result(1))),
                "{out}"
            );
        }
    }

    #[test]
    fn from_failures_on_all_is_shown_until_the_next_program() {
        let printed = "failures:

---- b stdout ----
running 9 tests
test x ... ok
test result: ok. 0 passed; 9 failed
   Compiling demo v0.1.0 (/w)
error: test failed, to rerun pass `--lib`

failures:
    b

test result: FAILED. 1 passed; 1 failed; 0 ignored
error: test failed, to rerun pass `--lib`
     Running tests/next.rs (target/debug/deps/next-1)
";
        let next = "running 1 test\ntest c ... ok\n";
        let raw = format!(
            "running 2 tests\ntest a ... ok\ntest b ... FAILED\n{printed}{next}{}",
            result(1)
        );
        for merged in [false, true] {
            // Only from one pipe is it known what the next program prints
            let next = if merged { "running 1 test\n" } else { next };
            let expected = format!(
                "running 2 tests\ntest b ... FAILED\n{printed}{next}{}",
                result(1)
            );
            assert_eq!(tested(&raw, merged), expected);
        }
    }

    #[test]
    fn verbose_output_keeps_the_commands_cargo_runs() {
        let running = "     Running `rustc --crate-name demo src/lib.rs`\n";
        let fresh = "       Fresh dep v1.0.0\n";
        let raw = &format!("{fresh}   Compiling demo v0.1.0 (/w)\n{running}");
        for (args, expected) in [
            ("build", String::new()),
            ("build -v", format!("{fresh}{running}")),
            ("test -vv", format!("{fresh}{running}")),
            ("-v check", format!("{fresh}{running}")),
            ("clippy --verbose", format!("{fresh}{running}")),
            // The name of a package, and an option of the tests
            ("build -pserve", String::new()),
            ("test -- -v", String::new()),
        ] {
            for (merged, stderr) in [(false, true), (true, false)] {
                assert_eq!(
                    filtered(&mut filter(args, merged), &[(stderr, raw)], true),
                    expected,
                    "{args}"
                );
            }
        }
    }

    #[test]
    fn the_subcommand_is_found_after_the_options_for_all_of_them() {
        for (args, found, streamed) in [
            ("test", Some("test"), true),
            ("t --lib", Some("t"), true),
            ("+nightly test", Some("test"), true),
            ("--locked --offline -qv b", Some("b"), true),
            ("--color always check", Some("check"), true),
            (
                "--config=x.y=1 -Zunstable -C dir clippy",
                Some("clippy"),
                true,
            ),
            ("--config test build", Some("build"), true),
            ("run test", Some("run"), false),
            // An unknown option can take a value
            ("--new test", None, false),
            ("--version", None, false),
            ("-", None, false),
            ("--config", None, false),
            ("+nightly", None, false),
        ] {
            let args: Vec<String> = args.split(' ').map(str::to_string).collect();
            assert_eq!(subcommand(&args), found, "{args:?}");
            assert_eq!(streams(&args), streamed, "{args:?}");
        }
        for (word, key) in [
            ("test", "cargo:test"),
            ("my-tool_2", "cargo:my-tool_2"),
            ("--config=token=\"SECRET\"", "cargo:other"),
            ("-", "cargo:other"),
            ("+nightly", "cargo:other"),
        ] {
            assert_eq!(event_key("cargo", word), key);
        }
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
