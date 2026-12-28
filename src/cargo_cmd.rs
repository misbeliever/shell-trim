use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::{Command, ExitCode};

use crate::cli::ExecTrimOptions;
use crate::stream::{Filter, Keep};
use crate::wrap::{Mode, Tool, combine_streams};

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

/// Whether `trm cargo` with these arguments filters the output here, where the environment
/// and Cargo's configuration files can also make the tests show what they print.
pub(crate) fn filters_here(args: &[String]) -> bool {
    filters(args) && !(is_test(subcommand(args)) && tests_print_here(args))
}

/// The same as far as the arguments tell, which is all that is known of a command that ran
/// in another folder.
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
    if opts.raw || !filters_here(&opts.args) {
        return tool.passthrough();
    }
    if streams(&opts.args) {
        // Cargo takes only `true` or `false` there
        let quiet = std::env::var("CARGO_TERM_QUIET").is_ok_and(|v| v == "true");
        let mut filter = CargoFilter {
            merged,
            ..CargoFilter::from_args(&opts.args, quiet)
        };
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

/// Whether the output of the tests cannot be told from the lines about them: they print it
/// as they run, or the run can end before all of its tests did.
fn shows_test_output(args: &[String]) -> bool {
    args.iter().any(|a| {
        matches!(
            a.as_str(),
            "--nocapture" | "--no-capture" | "--show-output" | "--fail-fast"
        ) || a.contains(PRINT_VARIABLE)
    })
}

/// With any value but `0`, tests print as they do with `--nocapture`.
const PRINT_VARIABLE: &str = "RUST_TEST_NOCAPTURE";

/// Whether this environment or a configuration file sets that variable for the tests.
fn tests_print_here(args: &[String]) -> bool {
    std::env::var(PRINT_VARIABLE).is_ok_and(|v| v != "0")
        || configs(args).iter().any(|path| {
            // Cargo sets the variables of `[env]` for the tests. The name in a comment
            // brings Cargo's own output, which is never wrong
            let named = || {
                std::fs::read(path)
                    .is_ok_and(|text| String::from_utf8_lossy(&text).contains(PRINT_VARIABLE))
            };
            // Reading a pipe, as from `<(…)`, would take its text away from Cargo
            std::fs::metadata(path).is_ok_and(|file| !file.is_dir() && (!file.is_file() || named()))
        })
}

/// The files Cargo reads its configuration from: in the current folder or the one after
/// `-C`, in those above it, in Cargo's home, and those named with `--config`.
fn configs(args: &[String]) -> Vec<PathBuf> {
    let mut words = args.iter().map(String::as_str).take_while(|&w| w != "--");
    let mut from = std::env::current_dir().unwrap_or_default();
    let mut named = Vec::new();
    while let Some(word) = words.next() {
        if let Some(file) = word.strip_prefix("--config") {
            named.extend(file.strip_prefix('=').or_else(|| words.next()));
        } else if let Some(folder) = word.strip_prefix("-C") {
            let next = folder.is_empty().then(|| words.next()).flatten();
            from.push(next.unwrap_or(folder));
        }
    }
    let home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::home_dir().unwrap_or_default().join(".cargo"));
    from.ancestors()
        .map(|folder| folder.join(".cargo"))
        .chain([home])
        .flat_map(|folder| ["config.toml", "config"].map(|name| folder.join(name)))
        // `--config` also takes `key=value`, which is no file
        .chain(named.iter().map(|file| from.join(file)))
        .collect()
}

/// Whether an option without a value is among the arguments, alone or as in `-vq`. The
/// letters after one of `valued` are its value.
fn has_switch(args: &[String], letter: char, long: &str, valued: &str) -> bool {
    args.iter().any(|arg| {
        arg == long
            || arg.strip_prefix('-').is_some_and(|letters| {
                !letters.starts_with('-')
                    && letters
                        .chars()
                        .take_while(|c| !valued.contains(*c))
                        .any(|c| c == letter)
            })
    })
}

/// Whether each test is printed as one character, not with its name: with `-q`, which Cargo
/// passes on, also when it is `set` in the environment and no `-v` is given.
fn prints_marks(own: &[String], harness: &[String], set: bool) -> bool {
    let mut words = harness.iter().map(String::as_str);
    let mut format = None;
    while let Some(word) = words.next() {
        if let Some(value) = word.strip_prefix("--format") {
            format = value.strip_prefix('=').or_else(|| words.next());
        }
    }
    match format {
        Some(format) => format == "terse",
        None => {
            set && !has_switch(own, 'v', "--verbose", CARGO_VALUED)
                || has_switch(own, 'q', "--quiet", CARGO_VALUED)
                || has_switch(harness, 'q', "--quiet", "Z")
        }
    }
}

/// Cargo's short options that take a value.
const CARGO_VALUED: &str = "pFjZC";

/// Hides Cargo's progress and, for `cargo test`, the lines of passing tests.
/// Anything unfamiliar is shown: it may be all a stalled run says.
///
/// What it says about tests rests on what libtest always does. It prints an empty line,
/// `running N tests`, then a line for each test or, with `-q`, a mark, then an empty line and
/// one result whose numbers add up to N. A program that ends early prints no result. All
/// else can be the text of a test, of a program it starts, or of another harness.
#[derive(Default)]
struct CargoFilter {
    test: bool,
    /// Both streams come through one pipe
    merged: bool,
    /// The tests have marks instead of names
    quiet: bool,
    /// `-v` asks for the commands Cargo runs
    verbose: bool,
    failures: Option<Failures>,
    /// In a failing build script's output, which Cargo prints indented under
    /// `--- stdout` and `--- stderr`
    in_build_output: bool,
    /// The line before was empty, as it is before a result, or can end with a mark. There
    /// the empty line only ends the marks, which Cargo's settings can ask for as well as `-q`
    blank: bool,
    /// The line before was shown and is not Cargo's or libtest's own, so an empty line after
    /// it can be part of the same text
    after_text: bool,
    /// This line is that of a test or the start of a run
    known: bool,
    /// Cargo names each program before it runs, so all runs since then are from one program
    borders: bool,
    /// The results that belong into the total, in their order
    results: Vec<Counts>,
    /// A test can have printed the last of them, and then that of the run follows
    unsure: bool,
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
    /// The tests with a line of their own so far. Those that passed or were ignored are hidden
    seen: Counts,
    /// Tests that passed or were ignored while this run had no room for them, so they were
    /// taken for those of a run around it
    extra: (usize, usize),
    /// How many results there were when it began. If it ends too, its tests started the runs
    /// that ended since, and those are not in the total
    results: usize,
    /// What follows is not from this run: a run around it has ended, or Cargo has named
    /// another program. But a test of it can have run that Cargo, and then it goes on
    past: bool,
    /// None of its tests started what follows either: a run around it has ended, or Cargo has
    /// said that its program failed
    over: bool,
}

impl Run {
    /// Whether every test of the run had its line and they add up to this result.
    fn adds_up_to(&self, counts: Counts) -> bool {
        let filtered = counts.filtered;
        Counts {
            filtered,
            ..self.seen
        } == counts
    }

    /// Whether the lines of its tests agree with this result as far as they were read: with
    /// all of them, they add up to it.
    fn allows(&self, counts: Counts) -> bool {
        self.seen.passed <= counts.passed
            && self.seen.failed <= counts.failed
            && self.seen.ignored <= counts.ignored
    }

    /// Takes tests that passed or were ignored away from the runs they were taken for: they are
    /// in the result of another one.
    fn take_back<'a>(runs: impl Iterator<Item = &'a mut Run>, tests: (usize, usize)) {
        let (mut passed, mut ignored) = tests;
        for Run { seen, .. } in runs {
            let own = (passed.min(seen.passed), ignored.min(seen.ignored));
            (passed, ignored) = (passed - own.0, ignored - own.1);
            (seen.passed, seen.ignored) = (seen.passed - own.0, seen.ignored - own.1);
        }
    }
}

/// The part of libtest's output that starts with `failures:`: what each failing test
/// printed, under `---- name stdout ----`, then `failures:` again and their names. A test
/// can print the output of another run, even one with the same test.
#[derive(Default)]
struct Failures {
    /// The first heading, and how often it was there
    first: Option<String>,
    headings: usize,
    /// How many lists of names have this test
    lists: usize,
    /// These lines can be names: no heading has come since the last `failures:`
    names: bool,
    /// The first test is among them
    listed: bool,
    /// The runs that began here, with their number of tests and of `failures:` lines
    runs: Vec<(usize, usize)>,
    /// The counts of the last line that could be the result but did not end this part
    result: Option<Counts>,
    /// Only empty lines have come since that line
    after_result: bool,
    /// A test can have printed that line: it started a run with as many tests
    printed: bool,
}

impl Failures {
    fn line(&mut self, line: &str) {
        if line == "failures:" {
            (self.names, self.listed) = (true, false);
            if let Some(run) = self.runs.last_mut() {
                run.1 += 1;
            }
        } else if let Some(heading) = line
            .strip_prefix("---- ")
            .and_then(|heading| heading.strip_suffix(" ----"))
        {
            self.names = false;
            let first = self.first.get_or_insert_with(|| heading.to_string());
            self.headings += usize::from(first == heading);
        } else if let Some(name) = line.strip_prefix("    ")
            && let Some(first) = &self.first
            && self.names
            && !self.listed
        {
            // `---- name stdout ----`; other harnesses write another word there, or none
            self.listed = first
                .strip_prefix(name)
                .is_some_and(|rest| rest.is_empty() || rest.rfind(' ') == Some(0));
            self.lists += usize::from(self.listed);
        }
    }

    /// Whether this result is that of a run that a failing test printed. A run with failures
    /// has two `failures:` lines before its result, so one that was cut off gets none.
    fn is_printed(&mut self, counts: Counts) -> bool {
        let at = self.runs.iter().rposition(|&(tests, lists)| {
            tests == counts.tests() && (counts.failed == 0 || lists > 1)
        });
        self.runs.truncate(at.unwrap_or(self.runs.len()));
        at.is_some()
    }

    /// Whether the names of the failing tests have just been listed, so the result is next.
    fn complete(&self) -> bool {
        self.listed && self.lists >= self.headings
    }
}

impl CargoFilter {
    fn from_args(args: &[String], quiet: bool) -> Self {
        let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
        let (own, harness) = args.split_at(end);
        Self {
            test: is_test(subcommand(args)),
            quiet: prints_marks(own, harness, quiet),
            verbose: has_switch(own, 'v', "--verbose", CARGO_VALUED),
            ..Self::default()
        }
    }

    /// Whether this is the result of the run whose last one a test printed.
    fn replaces(&self, counts: Counts) -> bool {
        let last = self.results.last().filter(|_| self.unsure);
        last.is_some_and(|last| last.tests() == counts.tests())
    }

    /// The run a result can be from: the last one with as many tests. A test that runs Cargo
    /// prints the start of other programs too, so a run can end after them.
    fn run_of(&self, counts: Counts) -> Option<usize> {
        let last = |past: bool| {
            let same = |run: &Run| run.tests == counts.tests() && run.past == past;
            self.open.iter().rposition(same)
        };
        last(false).or_else(|| last(true))
    }

    /// Takes a result line. It is hidden only if it is sure to be in the total and says no
    /// more than the lines of the tests did.
    fn result(&mut self, counts: Counts) -> Keep {
        let Some(at) = self.run_of(counts) else {
            if self.replaces(counts) {
                self.results.pop();
                self.results.push(counts);
            }
            return Keep::Show;
        };
        let run = self.open.remove(at);
        let (before, later) = self.open.split_at_mut(at);
        let exact = later.is_empty() && run.adds_up_to(counts);
        // Only where Cargo names the programs is it known that a test started this run. If
        // the outermost has as many tests, the result can still be its own
        let inside = self.borders
            && before
                .iter()
                .find(|run| !run.past)
                .is_some_and(|run| run.tests != counts.tests());
        self.results.truncate(run.results);
        if !inside {
            self.results.push(counts);
        }
        self.unsure = !inside && !exact;
        // Its tests that end after a run they started was cut off were taken for those of
        // that run
        let missing = (
            counts.passed.saturating_sub(run.seen.passed),
            counts.ignored.saturating_sub(run.seen.ignored),
        );
        Run::take_back(later.iter_mut(), missing);
        // This run did go on, so what had no room in it can be its own
        Run::take_back(before.iter_mut().rev(), run.extra);
        for inner in later {
            (inner.past, inner.over) = (true, true);
            inner.results = self.results.len();
        }
        if exact && before.iter().all(|run| run.over) {
            Keep::Progress
        } else {
            Keep::Show
        }
    }

    /// Counts tests with a line for the run they are from. `false` if there is none they can
    /// surely be from: a program printed the line itself. Marks can say how many tests the run has.
    fn named(&mut self, passed: usize, failed: usize, ignored: usize, of: Option<usize>) -> bool {
        let room = |run: &Run| {
            !run.past
                && run.seen.tests() + passed + failed + ignored <= run.tests
                && of.is_none_or(|tests| tests == run.tests)
        };
        let Some(at) = self.open.iter().rposition(room) else {
            return false;
        };
        let (runs, later) = self.open.split_at_mut(at + 1);
        let run = &mut runs[at];
        // Another run has ended since. If Cargo did not name its program, that can have been the
        // next one, and this line one of a program after it
        if !self.borders && self.results.len() > run.results {
            return false;
        }
        run.seen.passed += passed;
        run.seen.failed += failed;
        run.seen.ignored += ignored;
        if let Some(full) = later.iter_mut().rfind(|run| !run.past) {
            full.extra.0 += passed;
            full.extra.1 += ignored;
        }
        self.known = true;
        true
    }

    /// The sum of the results that are in the total, if there are any.
    fn total(&self, success: bool) -> Option<Counts> {
        // A test of a run that was cut off can have started those after it. No program that
        // Cargo ran had failures if Cargo succeeded
        let mut cut = self.open.iter().filter(|run| !run.over);
        let sure = cut.next().map_or(self.results.len(), |run| run.results);
        let own = |&(at, counts): &(usize, &Counts)| !success || counts.failed == 0 || at < sure;
        let results = self.results.iter().enumerate().filter(own);
        results
            .map(|(_, counts)| *counts)
            .reduce(|sum, counts| Counts {
                passed: sum.passed + counts.passed,
                failed: sum.failed + counts.failed,
                ignored: sum.ignored + counts.ignored,
                measured: sum.measured + counts.measured,
                filtered: sum.filtered + counts.filtered,
            })
    }

    /// `a run of 4 tests has no "test result" line: 2 passed; 1 ignored`, for the runs that
    /// were cut off: the lines of those tests are hidden.
    fn without_result(&self, success: bool) -> Option<String> {
        let mut cut = Vec::new();
        for run in &self.open {
            let Counts {
                passed, ignored, ..
            } = run.seen;
            // `running 3 tests` in the output of a test that passed can be mere text
            if run.tests > 0 && (!run.over || !success || passed + ignored > 0) {
                cut.push((run.tests, passed, ignored));
            }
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

    /// Whether this is Cargo's line for the next program it runs (`true`), or for one that has
    /// failed. A program that was cut off can leave text in front. Only from one pipe is the
    /// order of the two streams known.
    fn border(&self, line: &str) -> Option<bool> {
        if !self.merged {
            return None;
        }
        // Without `-v`, a command in backticks is from `cargo run` in a test
        let named = ["     Running ", "   Doc-tests "].iter().any(|start| {
            line.find(start).is_some_and(|at| {
                is_status_line(&line[at..]) && (self.verbose || !line[at..].contains("Running `"))
            })
        });
        (named || line.contains("error: test failed, to rerun pass ")).then_some(named)
    }

    /// Ends the runs before such a line.
    fn next_program(&mut self, line: &str) {
        let Some(named) = self.border(line) else {
            return;
        };
        for run in &mut self.open {
            run.over |= !named && !run.past;
            run.past = true;
        }
        self.borders |= named;
        self.unsure = false;
    }

    /// Where a failing test printed only a part of a run with its own name or as many tests,
    /// what it printed does not tell which result ends the failures, but the next line of
    /// Cargo or of libtest does. That of libtest can be from a test that starts a run of itself
    /// twice. The lines of the tests must agree with the result.
    fn end_failures(&mut self, line: &str) {
        if !line.is_empty()
            && let Some(failures) = &mut self.failures
            && std::mem::take(&mut failures.after_result)
            && let Some(counts) = failures.result
            && (!failures.printed && running(line).is_some() || self.border(line).is_some())
            && let Some(at) = self.run_of(counts)
            && self.open[at].allows(counts)
        {
            self.failures = None;
            self.result(counts);
        }
    }

    /// Whether these lines are what the failing tests printed.
    fn in_failures(&self) -> bool {
        self.failures.as_ref().is_some_and(|f| f.first.is_some())
    }

    fn judge(&mut self, stderr: bool, raw: &str, line: &str) -> Keep {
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
        let status = is_status_line(line) && (stderr || self.merged && !self.in_failures());
        if stderr || status {
            if crate::stream::diagnostic(line) {
                return Keep::Show;
            }
            // `Finished` ends a build's output, but `cargo test` goes on to its tests
            let finished = trimmed.starts_with("Finished ");
            // All that `-v` adds
            let asked =
                self.verbose && (trimmed.starts_with("Running `") || trimmed.starts_with("Fresh "));
            return if status && !asked && (self.test || !finished) {
                Keep::Progress
            } else {
                Keep::Show
            };
        }
        if !self.test {
            return Keep::Show;
        }
        let result = parse_test_result_counts(line);
        let running = running(line);
        let run = result.and_then(|counts| self.run_of(counts));
        // libtest puts an empty line before a result. Another harness may not, but once all
        // tests have ended no test can print this line
        let placed = self.blank
            || result.zip(run).is_some_and(|(counts, at)| {
                at + 1 == self.open.len() && self.open[at].adds_up_to(counts)
            });
        // A test can have printed a result that was taken for that of its run
        let replaces = result.is_some_and(|counts| self.replaces(counts));
        if let Some(failures) = self.failures.as_mut().filter(|f| f.first.is_some()) {
            let ends = result.is_some_and(|counts| {
                let printed = failures.is_printed(counts);
                // The result has as many tests as the run
                let fits = placed && (run.is_some() || replaces || self.open.is_empty());
                if fits && (!printed || failures.listed) {
                    failures.result = Some(counts);
                    failures.after_result = true;
                    failures.printed = printed;
                }
                let own = fits && !printed;
                // One without failures follows only if a passing test printed the heading
                own && if counts.failed > 0 {
                    failures.complete()
                } else {
                    run.is_some_and(|at| self.open[at].allows(counts))
                }
            });
            if !ends {
                failures.runs.extend(running.map(|tests| (tests, 0)));
                failures.line(line);
                return Keep::Show;
            }
        }
        // `test result: ok. 15 passed; 0 failed; 0 ignored; ...` goes into one total. Another
        // line starting so is shown
        if let Some(counts) = result {
            if !placed {
                return Keep::Show;
            }
            self.failures = None;
            return self.result(counts);
        }
        if let Some(tests) = running {
            // Also after a `failures:` that a program printed before it was cut off
            self.failures = None;
            self.known = true;
            self.unsure = false;
            // While another run is open, a test may have printed this
            let keep = if self.open.iter().all(|run| run.over) {
                Keep::Hide
            } else {
                Keep::Show
            };
            self.open.push(Run {
                tests,
                results: self.results.len(),
                ..Run::default()
            });
            return keep;
        }
        if line == "failures:" {
            self.failures.get_or_insert_default();
        }
        if let Some(failures) = &mut self.failures {
            failures.line(line);
            return Keep::Show;
        }
        if line.is_empty() {
            // libtest's own stand around its other lines, never between two tests
            let own = !self.after_text
                && self
                    .open
                    .iter()
                    .rfind(|run| !run.past)
                    .is_none_or(|run| run.seen.tests() == run.tests);
            return if own { Keep::Hide } else { Keep::Show };
        }
        if self.quiet {
            self.marks(line)
        } else {
            self.name(raw, line)
        }
    }

    /// `test name ... ok`
    fn name(&mut self, raw: &str, line: &str) -> Keep {
        // libtest colors the verdict of a test, never its name
        let colored = raw
            .split("... ")
            .next()
            .is_some_and(|name| name.contains('\x1b'));
        let Some(test) = line.strip_prefix("test ").filter(|_| !colored) else {
            return Keep::Show;
        };
        let reason = ignore_reason(line);
        let hidden = match test.rsplit_once("... ") {
            _ if reason.is_some() => self.named(0, 0, 1, None),
            Some((_, "ok")) => self.named(1, 0, 0, None),
            Some((_, "ignored")) => self.named(0, 0, 1, None),
            Some((_, "FAILED")) => {
                self.named(0, 1, 0, None);
                false
            }
            _ => false,
        };
        if !hidden {
            return Keep::Show;
        }
        if let Some(reason) = reason {
            *self.reasons.entry(reason.to_string()).or_default() += 1;
        }
        Keep::Hide
    }

    /// `cargo test -q` marks each test with one character, and says how far it is after
    /// many of them or before the name of a failing one: `.i 2/9`. From one pipe, what Cargo
    /// prints after a run that was cut off stands in the same line.
    fn marks(&mut self, line: &str) -> Keep {
        if line.ends_with(" --- FAILED") {
            self.named(0, 1, 0, None);
            return Keep::Show;
        }
        let after = line.trim_start_matches(['.', 'i', 'F']);
        let marks = &line[..line.len() - after.len()];
        let of = after.strip_prefix(' ').and_then(|progress| {
            let (done, all) = progress.split_once('/')?;
            done.parse::<usize>().ok()?;
            all.parse::<usize>().ok()
        });
        let progress = after.is_empty() || of.is_some();
        if marks.is_empty() || !(progress || after.starts_with("error: ") || is_status_line(after))
        {
            return Keep::Show;
        }
        let count = |mark: char| marks.matches(mark).count();
        let own = self.named(count('.'), count('F'), count('i'), of);
        // An empty line after Cargo's is part of its error
        self.known &= progress;
        // Older versions mark a failing test and leave out its name
        if own && progress && count('F') == 0 {
            Keep::Hide
        } else {
            Keep::Show
        }
    }
}

impl Filter for CargoFilter {
    fn line(&mut self, stderr: bool, raw: &str) -> Keep {
        let line = &*uncolored(raw);
        if !stderr {
            self.end_failures(line);
        }
        let in_failures = self.in_failures();
        let keep = self.judge(stderr, raw, line);
        if !in_failures {
            self.next_program(line);
        }
        if !stderr {
            self.blank = line.is_empty() || line.ends_with(['.', 'i', 'F']);
            let known = std::mem::take(&mut self.known)
                || is_status_line(line)
                || parse_test_result_counts(line).is_some();
            self.after_text = matches!(keep, Keep::Show) && !known;
        }
        keep
    }

    fn merged(&self) -> bool {
        self.merged
    }

    fn summary(&mut self, success: bool, _shown_stdout: bool) -> Option<String> {
        // Another test harness may name the failing tests in its own way
        if let Some(counts) = self.failures.take().and_then(|failures| failures.result) {
            self.result(counts);
        }
        let mut summary = String::new();
        if let Some(counts) = self.total(success) {
            let Counts {
                passed,
                failed,
                ignored,
                measured,
                filtered,
            } = counts;
            // Cargo knows best: a test can start a run that is meant to fail
            let status = if success { "ok" } else { "FAILED" };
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
        summary.extend(self.without_result(success));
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

/// How many tests a run has: libtest's `running 3 tests`.
fn running(line: &str) -> Option<usize> {
    let rest = line.strip_prefix("running ")?;
    let tests = rest.strip_suffix(" tests").or(rest.strip_suffix(" test"))?;
    tests.parse().ok()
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

    /// The filter for `cargo` with these arguments.
    fn filter(args: &str, merged: bool) -> CargoFilter {
        let args: Vec<String> = args.split(' ').map(str::to_string).collect();
        CargoFilter {
            merged,
            ..CargoFilter::from_args(&args, false)
        }
    }

    /// What `trm cargo test` prints for this on stdout.
    fn tested(raw: &str, success: bool) -> String {
        filtered(&mut filter("test", false), &[(false, raw)], success)
    }

    /// The last lines of a run: libtest puts an empty line before and after its result.
    fn result(passed: usize, failed: usize, ignored: usize) -> String {
        let word = if failed > 0 { "FAILED" } else { "ok" };
        format!(
            "\ntest result: {word}. {passed} passed; {failed} failed; {ignored} ignored; 0 measured; 0 filtered out; finished in 0.01s\n\n"
        )
    }

    /// Such a result where it is shown.
    fn shown(passed: usize, failed: usize, ignored: usize) -> String {
        result(passed, failed, ignored).trim().to_string() + "\n"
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
            let pieces = [(
                false,
                "running 1 test
test tests::breaks ... FAILED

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
            let out = filtered(&mut filter("test", merged), &pieces, false);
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
        let passing = format!(
            "running 2 tests\ntest a ... ok\ntest b ... ignored\n{}\nrunning 2 tests\n..{}",
            result(1, 0, 1),
            result(2, 0, 0)
        );
        // The marks of `-q` are read only with it. Cargo's settings can ask for them too
        let pieces = [(true, progress), (false, &passing)];
        assert_eq!(
            filtered(&mut filter("test", false), &pieces, true),
            format!(
                "..\n{}test result: ok. 3 passed; 0 failed; 1 ignored\n",
                shown(2, 0, 0)
            )
        );
        assert_eq!(
            filtered(&mut filter("test -q", false), &pieces, true),
            format!(
                "test a ... ok\ntest b ... ignored\n\n{}test result: ok. 3 passed; 0 failed; 1 ignored\n",
                shown(1, 0, 1)
            )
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
        let out = tested(failing, false);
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
                    let line = format!("test result: ok. {counts}");
                    let counts = parse_test_result_counts(&line).unwrap();
                    let tests = counts.tests();
                    let lines = |n: usize, word: &str| format!("test a ... {word}\n").repeat(n);
                    format!(
                        "running {tests} tests\n{}{}\n{line}\n",
                        lines(counts.passed, "ok"),
                        lines(counts.ignored, "ignored")
                    )
                })
                .collect();
            tested(&raw, true)
        };
        let none = "0 passed; 0 failed; 0 ignored; 0 measured; 7 filtered out";
        assert_eq!(
            run(&[none, none]),
            "test result: ok. 0 passed; 0 failed; 14 filtered out\n"
        );
        // A test that aborts leaves only the counts of the other binaries
        let raw = format!("running 1 test\nrunning 0 tests\n\ntest result: ok. {none}\n");
        assert_eq!(
            tested(&raw, false),
            format!(
                "running 0 tests\ntest result: ok. {none}\ntest result: FAILED. 0 passed; 0 failed\n{}",
                no_result("a run of 1 test", "")
            )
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
            // The total does not count benchmarks, so a result with some is shown as well
            let shown: String = results
                .iter()
                .filter(|counts| counts.contains("2 measured"))
                .map(|counts| format!("test result: ok. {counts}\n"))
                .collect();
            let out = run(results).replace("\n\n", "\n");
            assert_eq!(
                out.trim_start(),
                format!("{shown}test result: ok. {want}\n")
            );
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
            assert_eq!(
                filtered(&mut filter("test", merged), &[(false, raw)], false),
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

test result: FAILED. 0 passed; 1 failed; 6 ignored; 0 measured; 0 filtered out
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
            tested(raw, false),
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
        let two = "test a ... ok\ntest b ... ok\n";
        let done = &format!("\nrunning 2 tests\n{two}{}", result(2, 0, 0));
        let cut = "\nrunning 4 tests\ntest c ... ok\ntest d ... FAILED\ntest e ... ignored\n";
        let none = &format!("\nrunning 0 tests\n{}", result(0, 0, 0));
        let failed = |passed: usize| format!("test result: FAILED. {passed} passed; 0 failed\n");
        let total = &failed(2);
        let line = &no_result("a run of 4 tests", ": 1 passed; 1 ignored");
        // While a run is open, what another one prints between its tests is shown, since a
        // test can have started it
        let inner = |tests: usize| format!("\nrunning {tests} tests\n{}", shown(tests, 0, 0));
        for (raw, expected) in [
            (
                format!("{done}{cut}"),
                format!("test d ... FAILED\n{total}{line}"),
            ),
            // As with `--no-fail-fast`
            (
                format!("{cut}{done}"),
                format!("test d ... FAILED\n{}\n{total}{line}", inner(2)),
            ),
            (cut.to_string(), format!("test d ... FAILED\n{line}")),
            // A test that starts another run, which has its own result. What follows that can be
            // from another program, so it is shown
            (
                format!("running 1 test\n{done}test z ... ok\n{}", result(1, 0, 0)),
                format!(
                    "{}\ntest z ... ok\n\n{}{}",
                    inner(2),
                    shown(1, 0, 0),
                    failed(1)
                ),
            ),
            (
                format!("{cut}{cut}"),
                format!(
                    "test d ... FAILED\n\nrunning 4 tests\ntest d ... FAILED\n{}",
                    no_result("2 runs with 8 tests", ": 2 passed; 2 ignored")
                ),
            ),
            // It ended before any test did, as with `exit(0)`: no other line says so
            (
                "running 3 tests\n".to_string(),
                no_result("a run of 3 tests", ""),
            ),
            (
                format!("running 3 tests\n{none}"),
                format!(
                    "{}\n{}{}",
                    inner(0),
                    failed(0),
                    no_result("a run of 3 tests", "")
                ),
            ),
            // A program that a test starts can be cut off too
            (
                format!(
                    "running 2 tests\ntest a ... ok\nrunning 3 tests\ntest x ... ok\ntest b ... ok\n{}",
                    result(2, 0, 0)
                ),
                format!(
                    "running 3 tests\n\n{}{}{}",
                    shown(2, 0, 0),
                    failed(2),
                    no_result("a run of 3 tests", ": 1 passed")
                ),
            ),
            // All tests of the first run have ended, but the result came later: a test of the
            // second one can have printed it
            (
                format!("running 2 tests\n{two}running 5 tests\n{}", result(2, 0, 0)),
                format!(
                    "running 5 tests\n\n{}{}{}",
                    shown(2, 0, 0),
                    failed(2),
                    no_result("a run of 5 tests", "")
                ),
            ),
            // The tests of a program with its own harness are hidden, so they are counted
            (
                "running 3 tests\ntest a ... ok\ntest b ... ok\ntest spec ... ok\n1 spec ok\n"
                    .to_string(),
                format!("1 spec ok\n{}", no_result("a run of 3 tests", ": 3 passed")),
            ),
            // A result of another number of tests is not that of the run
            (
                format!("running 4 tests\ntest a ... ok\n{}", result(7, 0, 0)),
                format!(
                    "\n{}\n{}",
                    shown(7, 0, 0),
                    no_result("a run of 4 tests", ": 1 passed")
                ),
            ),
            (
                format!(
                    "running 9 tests\ntest a ... ok\nspec one\n{}",
                    result(3, 0, 0)
                ),
                format!(
                    "spec one\n\n{}\n{}",
                    shown(3, 0, 0),
                    no_result("a run of 9 tests", ": 1 passed")
                ),
            ),
            // With its own harness, a program can print anything
            (
                "test parse ... ok\n......\ntest x ... ignored, slow\n.E.\n\nend\n".to_string(),
                "test parse ... ok\n......\ntest x ... ignored, slow\n.E.\n\nend\n".to_string(),
            ),
            // More tests than the run has are not its own
            (
                "running 2 tests\ntest a ... ok\n...\ntest b ... ignored, slow\ntest c ... ok\n"
                    .to_string(),
                format!(
                    "...\ntest c ... ok\n{}  1 ignored: slow\n",
                    no_result("a run of 2 tests", ": 1 passed; 1 ignored")
                ),
            ),
            // What a program says is no run
            (
                "running integration tests\n  running 3 tests\nrunning 0 tests\n".to_string(),
                "running integration tests\n  running 3 tests\n".to_string(),
            ),
            // A program that was cut off after its own `failures:`
            (
                format!("running 1 test\nfailures:\n{done}"),
                format!(
                    "failures:\n{}\n{total}{}",
                    inner(2),
                    no_result("a run of 1 test", "")
                ),
            ),
        ] {
            assert_eq!(tested(&raw, false), expected, "{raw}");
        }
    }

    /// `cargo test -q` prints marks, and the name of a failing test.
    #[test]
    fn marks_are_counted_only_where_libtest_prints_them() {
        let quiet = |raw: &str| filtered(&mut filter("test -q", false), &[(false, raw)], false);
        for (raw, expected) in [
            (
                "running 90 tests\n....i 5/90\nm::x --- FAILED\n..\n",
                format!(
                    "m::x --- FAILED\n{}",
                    no_result("a run of 90 tests", ": 6 passed; 1 ignored")
                ),
            ),
            (
                "running 3 tests\n..error: test failed, to rerun pass `--lib`\n\nCaused by:\n",
                format!(
                    "..error: test failed, to rerun pass `--lib`\n\nCaused by:\n{}",
                    no_result("a run of 3 tests", ": 2 passed")
                ),
            ),
            (
                "running 2 tests\n.E.\nid: 7\ntest odd ... name ... ok\ntest a ... ok\n",
                format!(
                    ".E.\nid: 7\ntest odd ... name ... ok\ntest a ... ok\n{}",
                    no_result("a run of 2 tests", "")
                ),
            ),
            // Older versions mark a failing test and leave out its name
            (
                "running 4 tests\n.F.\n",
                format!(".F.\n{}", no_result("a run of 4 tests", ": 2 passed")),
            ),
            // How far another run is
            (
                "running 4 tests\n.. 2/9\n.\n",
                format!(".. 2/9\n{}", no_result("a run of 4 tests", ": 1 passed")),
            ),
        ] {
            assert_eq!(quiet(raw), expected, "{raw}");
        }
        // Marks that a test printed left no room for all those of its run
        for (marks, ended) in [("...", result(5, 0, 0)), ("iii", result(2, 0, 3))] {
            let raw = format!("running 3 tests\nrunning 5 tests\n....\n{marks}{ended}");
            let out = quiet(&raw);
            assert!(out.ends_with(&no_result("a run of 3 tests", "")), "{out}");
        }
        // From two pipes, the next programs follow a run that was cut off without a border
        let next = format!(
            "running 4 tests\ntest a ... ok\n\nrunning 1 test\ntest b ... ok\n{}own harness\ntest c ... ok\n",
            result(1, 0, 0)
        );
        let out = tested(&next, false);
        assert!(out.contains("own harness\ntest c ... ok\n"), "{out}");
        assert!(
            out.ends_with(&no_result("a run of 4 tests", ": 1 passed")),
            "{out}"
        );
        // Without `-q`, a program's progress can look the same
        assert_eq!(
            tested("running 9 tests\n....\ntest a ... ok\ni 5\n", false),
            format!("....\ni 5\n{}", no_result("a run of 9 tests", ": 1 passed"))
        );
        for (args, marks) in [
            ("test", false),
            ("test --quiet", true),
            ("test -vq", true),
            ("test -pq", false),
            ("test -- -q", true),
            ("test -- --format=terse", true),
            ("test -- --format terse", true),
            ("test -q -- --format=pretty", false),
            ("-q test", true),
        ] {
            assert_eq!(filter(args, false).quiet, marks, "{args}");
        }
        // `CARGO_TERM_QUIET=true`
        for (args, marks) in [
            ("test", true),
            ("test -v", false),
            ("test -- --format=pretty", false),
        ] {
            let args: Vec<String> = args.split(' ').map(str::to_string).collect();
            assert_eq!(CargoFilter::from_args(&args, true).quiet, marks, "{args:?}");
        }
    }

    /// Each run is told by its own number of tests, so nothing that a run prints or leaves
    /// out changes what is said about it or another one.
    #[test]
    fn what_tests_print_makes_no_run_look_cut_off() {
        let passed = |n: usize| format!("test result: ok. {n} passed; 0 failed\n");
        let ui = "test ui/a.rs ... ok\ntest ui/b.rs ... ok\ntest ui/c.rs ... ok\n";
        let two = "test a ... ok\ntest b ... ok\n";
        let ok = |n: usize| result(n, 0, 0);
        for (raw, expected) in [
            // As a test of macros prints, which compiles files; more than the run has are shown
            (
                format!("running 2 tests\n{ui}{two}{}", ok(2)),
                format!("test ui/c.rs ... ok\n{two}\n{}", passed(2)),
            ),
            // A run whose tests did not all have a line: its result is shown
            (
                format!("running 9 tests\n{ui}{two}{}", ok(9)),
                format!("\n{}{}", shown(9, 0, 0), passed(9)),
            ),
            (
                format!("running 2 tests\n...\n{two}{}", ok(2)),
                format!("...\n{}", passed(2)),
            ),
            // A line that a test prints like a result is not in the total, also not where it
            // has as many tests as the run
            (
                format!(
                    "running 2 tests\ntest result: ok. 7 passed; 0 failed\ntest result: ok. 0 passed; 0 failed\ntest result: FAILED. 0 passed; 2 failed\n{two}{}",
                    ok(2)
                ),
                format!(
                    "test result: ok. 7 passed; 0 failed\ntest result: ok. 0 passed; 0 failed\ntest result: FAILED. 0 passed; 2 failed\n{}",
                    passed(2)
                ),
            ),
            (
                format!("running 2 tests\n{}{two}{}", result(0, 2, 0), ok(2)),
                format!("\n{}{two}\n{}{}", shown(0, 2, 0), shown(2, 0, 0), passed(2)),
            ),
            // Nor is that of a run that a test starts, which can be meant to fail
            (
                format!(
                    "running 1 test\n\nrunning 1 test\ntest x ... FAILED\n\nfailures:\n\n---- x stdout ----\nno\n\n\nfailures:\n    x\n{}test a ... ok\n{}",
                    result(0, 1, 0),
                    ok(1)
                ),
                format!(
                    "\nrunning 1 test\ntest x ... FAILED\nfailures:\n\n---- x stdout ----\nno\n\n\nfailures:\n    x\n\n{}\ntest a ... ok\n\n{}{}",
                    shown(0, 1, 0),
                    shown(1, 0, 0),
                    passed(1)
                ),
            ),
            // What only looks like the start of a run brings no line about it
            (
                format!(
                    "running 1 test\nrunning 3 tests\nall good\ntest a ... ok\n{}",
                    ok(1)
                ),
                format!(
                    "running 3 tests\nall good\n\n{}{}",
                    shown(1, 0, 0),
                    passed(1)
                ),
            ),
            // An empty line that a test printed
            (
                format!("running 2 tests\nfirst\n\nlast\n{two}{}", ok(2)),
                format!("first\n\nlast\n{}", passed(2)),
            ),
            // Tests that libtest names after other text are missing from no other run
            (
                format!(
                    "running 2 tests\nlogtest a ... ok\nlogtest b ... ok\n{}running 3 tests\n{two}",
                    ok(2)
                ),
                format!(
                    "logtest a ... ok\nlogtest b ... ok\n\n{}{}{}",
                    shown(2, 0, 0),
                    passed(2),
                    no_result("a run of 3 tests", ": 2 passed")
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
            assert_eq!(tested(&raw, true), expected, "{raw}");
        }
    }

    #[test]
    fn from_one_pipe_the_next_program_ends_the_runs_of_the_one_before() {
        let run = |args: &str, raw: &str| {
            let success = !raw.contains("error: test failed");
            filtered(&mut filter(args, true), &[(false, raw)], success)
        };
        let next = "     Running tests/h.rs (target/debug/deps/h-1)\n";
        let own = "test parse ... ok\n......\ntest x ... ignored, slow\n";
        let total = "test result: ok. 3 passed; 0 failed\n";
        for (cut, line) in [
            ("running 9 tests\ntest a ... ok\n", ": 1 passed"),
            ("running 9 tests\n", ""),
        ] {
            for next in [
                next,
                "   Doc-tests demo\n",
                "error: test failed, to rerun pass `--lib`\n",
            ] {
                let shown = if next.starts_with("error") { next } else { "" };
                assert_eq!(
                    run("test", &format!("{cut}{next}{own}")),
                    format!("{shown}{own}{}", no_result("a run of 9 tests", line))
                );
                // Another harness can print a result and no `running` line
                assert_eq!(
                    run("test", &format!("{cut}{next}{own}\n{total}")),
                    format!(
                        "{shown}{own}\n{total}{}",
                        no_result("a run of 9 tests", line)
                    )
                );
            }
        }
        // From two pipes the order of the lines is not known
        let pieces = [
            (false, "running 2 tests\ntest a ... ok\n"),
            (true, next),
            (
                false,
                "test b ... ok\n\ntest result: ok. 2 passed; 0 failed\n",
            ),
        ];
        assert_eq!(
            filtered(&mut filter("test", false), &pieces, true),
            "test result: ok. 2 passed; 0 failed\n"
        );
        // Cargo's line can follow what the program printed last in the same line
        assert_eq!(
            run("test -- -q", &format!("running 9 tests\n..{next}{own}")),
            format!(
                "..{next}{own}{}",
                no_result("a run of 9 tests", ": 2 passed")
            )
        );
        let failed = "test b ... error: test failed, to rerun pass `--lib`\n";
        assert_eq!(
            run(
                "test",
                &format!("running 9 tests\ntest a ... ok\n{failed}{own}")
            ),
            format!(
                "{failed}{own}{}",
                no_result("a run of 9 tests", ": 1 passed")
            )
        );
        // A test can run Cargo itself, and its own run goes on after that
        let inner = format!(
            "\nrunning 2 tests\ntest x ... ok\ntest y ... ok\n{}",
            result(2, 0, 0)
        );
        assert_eq!(
            run(
                "test",
                &format!(
                    "{next}\nrunning 1 test\n{next}{inner}test a ... ok\n{}",
                    result(1, 0, 0)
                )
            ),
            format!(
                "running 2 tests\n{}test a ... ok\n\n{}test result: ok. 1 passed; 0 failed\n",
                shown(2, 0, 0),
                shown(1, 0, 0)
            )
        );
        // Also after one of the programs of that Cargo has failed
        let fails = format!(
            "{next}\nrunning 1 test\ntest z ... FAILED\n{}error: test failed, to rerun pass `--lib`\n",
            result(0, 1, 0)
        );
        let raw = format!(
            "{next}\nrunning 1 test\n{fails}{next}{inner}test a ... ok\n{}",
            result(1, 0, 0)
        );
        let out = filtered(&mut filter("test", true), &[(false, &raw)], true);
        assert!(
            out.contains(&format!("running 2 tests\n{}", shown(2, 0, 0))),
            "{out}"
        );
        assert!(
            out.ends_with("test result: ok. 1 passed; 0 failed\n"),
            "{out}"
        );
        // `cargo run` in a test starts no other test program
        assert_eq!(
            run(
                "test",
                &format!(
                    "{next}\nrunning 1 test\n     Running `target/debug/demo`\ntest a ... ok\n{}",
                    result(1, 0, 0)
                )
            ),
            "test result: ok. 1 passed; 0 failed\n"
        );
    }

    /// The numbers of a run that a test prints can be those of another one.
    #[test]
    fn a_printed_run_takes_no_result_from_the_total() {
        let next = "     Running tests/h.rs (target/debug/deps/h-1)\n";
        let two = "test a ... ok\ntest b ... ok\n";
        let program = format!("{next}\nrunning 2 tests\n{two}{}", result(2, 0, 0));
        for (raw, total, runs) in [
            // Which of two runs has ended is unknown, but the result is counted
            (
                format!(
                    "{next}\nrunning 2 tests\nrunning 2 tests\n{two}{}",
                    result(2, 0, 0)
                ),
                "2 passed; 0 failed",
                Some("a run of 2 tests"),
            ),
            // Two results in a test's output are none of the program before
            (
                format!(
                    "{program}{next}\nrunning 5 tests\nrunning 2 tests\n{}{}{two}{two}test c ... ok\n{}",
                    result(1, 1, 0),
                    result(0, 2, 0),
                    result(5, 0, 0)
                ),
                "7 passed; 0 failed",
                None,
            ),
            // Another program prints one with the numbers of the program before
            (
                format!(
                    "{next}\nrunning 2 tests\nlogtest a ... ok\n{}{next}\ntest result: FAILED. 1 passed; 1 failed\n",
                    result(2, 0, 0)
                ),
                "2 passed; 0 failed",
                None,
            ),
            (
                format!(
                    "\nrunning 2 tests\nlogtest a ... ok\n{}\nrunning 5 tests\n\ntest result: FAILED. 1 passed; 1 failed\n",
                    result(2, 0, 0)
                ),
                "2 passed; 0 failed",
                Some("a run of 5 tests"),
            ),
            // Another harness prints a result alone, with the number of a run that is over
            (
                format!(
                    "running 2 tests\nrunning 3 tests\n{two}{}own harness\ntest c ... ok\n{}",
                    result(2, 0, 0),
                    result(3, 0, 0)
                ),
                "5 passed; 0 failed",
                None,
            ),
        ] {
            let merged = raw.starts_with(next);
            let out = filtered(&mut filter("test", merged), &[(false, &raw)], true);
            let line = runs.map_or(String::new(), |runs| no_result(runs, ""));
            assert!(
                out.ends_with(&format!("test result: ok. {total}\n{line}")),
                "{raw}=>\n{out}"
            );
            if raw.contains("own harness") {
                assert!(out.contains("own harness\ntest c ... ok\n"), "{out}");
            }
        }
    }

    /// What is known to be over started nothing that follows, so later programs take no lines.
    #[test]
    fn programs_after_one_that_was_cut_off_are_only_counted() {
        let next = "     Running tests/h.rs (target/debug/deps/h-1)\n";
        let error = "error: test failed, to rerun pass `--lib`\n";
        let ok = "test a ... ok\ntest b ... ok\n";
        let none = format!("{next}\nrunning 0 tests\n{}", result(0, 0, 0));
        let program = format!("{next}\nrunning 2 tests\n{ok}{}", result(2, 0, 0));
        let raw = format!("{next}\nrunning 4 tests\n{ok}{error}{none}{program}{none}{program}");
        assert_eq!(
            filtered(&mut filter("test", true), &[(false, &raw)], false),
            format!(
                "{error}test result: FAILED. 4 passed; 0 failed\n{}",
                no_result("a run of 4 tests", ": 2 passed")
            )
        );
        // `-q` leaves Cargo's `Running` out
        let marks = raw.replace(next, "").replace(ok, "..");
        assert_eq!(
            filtered(&mut filter("test -q", true), &[(false, &marks)], false),
            format!(
                "..{error}\ntest result: FAILED. 4 passed; 0 failed\n{}",
                no_result("a run of 4 tests", ": 2 passed")
            )
        );
        // A test that ended with success printed the start of a run
        let printed = format!(
            "{next}\nrunning 2 tests\nrunning 9 tests\n{ok}{}",
            result(2, 0, 0)
        );
        // Such a harness fails without telling Cargo
        let fails = format!(
            "{next}\nrunning 1 test\ntest c ... FAILED\n{}",
            result(0, 1, 0)
        );
        for merged in [false, true] {
            assert_eq!(
                filtered(
                    &mut filter("test", merged),
                    &[(false, &format!("{printed}{program}{fails}"))],
                    true
                )
                .replace(next, ""),
                format!(
                    "running 9 tests\n\n{}test c ... FAILED\ntest result: ok. 4 passed; 1 failed\n",
                    shown(2, 0, 0)
                )
            );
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

    /// A random output of `cargo test`, and what it holds.
    #[derive(Default)]
    struct Made {
        raw: String,
        quiet: bool,
        /// Cargo names each program in the same pipe
        borders: bool,
        noise: bool,
        success: bool,
        /// Texts that must be in the output as they are, in this order
        kept: Vec<String>,
        /// The runs without a result: whether one inside another run is known to be, their
        /// tests, and those passed or ignored whose lines are hidden
        cut: Vec<(bool, usize, [usize; 2])>,
        /// Of two runs with as many tests, one inside the other, only one has a result, so
        /// whose it is and whose lines are whose is unknown
        alike: bool,
        /// Marks of a run that was cut off stand in front of what the one around it prints, or
        /// lines that can be from either are shown
        glued: bool,
        texts: usize,
    }

    impl Made {
        fn text(&mut self) -> String {
            self.texts += 1;
            format!("text {}", self.texts)
        }

        fn keep(&mut self, line: String) {
            self.raw.push_str(&line);
            self.raw.push('\n');
            self.kept.push(line);
        }
    }

    /// Adds a run of up to five tests, which can start others, and returns the results that
    /// belong into the total. With `noise`, tests print lines like those of libtest.
    fn add_run(
        random: &mut dyn FnMut(u64) -> u64,
        made: &mut Made,
        around: &[usize],
        quiet: bool,
    ) -> Vec<[usize; 3]> {
        let tests = random(6) as usize;
        let ends = tests == 0 || random(4) > 0;
        let done = if ends {
            tests
        } else {
            random(tests as u64) as usize
        };
        let begins = format!("\nrunning {tests} tests\n");
        made.raw.push_str(&begins);
        let start = made.raw.len();
        let (mut own, mut hidden) = ([0; 3], [0; 2]);
        let mut inside = Vec::new();
        let mut failing = Vec::new();
        // The marks in the last line
        let mut column = 0;
        let cut_before = made.cut.len();
        for test in 0..done {
            let choice = random(16);
            if made.noise && choice < 6 {
                let text = made.text();
                let line = match choice {
                    0 => format!("{text}\ntest result: ok. {tests} passed; 0 failed"),
                    1 => format!("{text}\ntest result: FAILED. 0 passed; {tests} failed"),
                    2 => format!("{text}\n\nrunning 77 tests"),
                    3 if made.quiet => format!("{text}\ntest ui/x.rs ... ok"),
                    3 => format!("{text}\n....\ni 5"),
                    4 => format!("{text}\n\ntest result: ok. 80 passed; 0 failed"),
                    _ => format!("{text}\nfailures here"),
                };
                if choice == 2 {
                    let known = made.borders || ends;
                    made.cut.push((known, 77, [0; 2]));
                }
                made.keep(line);
                column = 0;
            } else if choice == 6 && around.len() < 2 {
                let around = [around, &[tests]].concat();
                let quiet = if made.noise { random(2) == 0 } else { quiet };
                inside.extend(add_run(random, made, &around, quiet));
                column = 0;
            }
            let verdict = random(6).saturating_sub(3) as usize;
            own[verdict] += 1;
            // Once a run inside has ended, the lines can be from another program
            let known = made.borders || inside.is_empty();
            made.glued |= !known && made.cut.len() > cut_before;
            if verdict != 1 && quiet == made.quiet && known {
                hidden[verdict / 2] += 1;
            }
            let name = format!("t{test}");
            match (quiet, verdict) {
                (true, 1) => {
                    if column > 0 {
                        made.raw.push_str(&format!(" {}/{tests}\n", test));
                    }
                    made.keep(format!("{name} --- FAILED"));
                    column = 0;
                }
                (true, _) => {
                    made.raw.push_str([".", "", "i"][verdict]);
                    column += 1;
                }
                (false, 1) => made.keep(format!("test {name} ... FAILED")),
                _ => {
                    let word = ["ok", "", "ignored"][verdict];
                    made.raw.push_str(&format!("test {name} ... {word}\n"));
                }
            }
            if verdict == 1 {
                failing.push(name);
            }
        }
        if !ends {
            if !quiet && random(3) == 0 {
                // As with one thread, which prints the name first
                made.raw.push_str(&format!("test t{done} ... "));
            }
            // Known to be inside another run once that has ended, or if Cargo names programs
            made.cut
                .push((made.borders && !around.is_empty(), tests, hidden));
            made.glued |= quiet && !around.is_empty();
            made.alike |= around.contains(&tests) || made.raw[start..].contains(&begins);
            return inside;
        }
        for cut in &mut made.cut[cut_before..] {
            cut.0 = true;
        }
        let [passed, failed, ignored] = own;
        if failed > 0 {
            let mut section = "failures:\n\n".to_string();
            for name in &failing {
                let text = made.text();
                section.push_str(&format!("---- {name} stdout ----\n{text}\n\n"));
                // A test that fails with the output of another run, or of its own once more
                match random(4) {
                    0 => section.push_str(&format!(
                        "running {tests} tests\ntest {name} ... FAILED\n\nfailures:\n\n---- {name} stdout ----\nno\n\n\nfailures:\n    {name}\n{}",
                        result(tests - 1, 1, 0)
                    )),
                    1 => section.push_str(&format!(
                        "running {tests} tests\ntest {name} ... ok\n{}",
                        result(tests, 0, 0)
                    )),
                    2 => section.push_str("running 3 tests\ntest x ... ok\n\nleft\n"),
                    _ => {}
                }
                section.push('\n');
            }
            section.push_str(&format!("\nfailures:\n    {}", failing.join("\n    ")));
            made.raw.push('\n');
            made.keep(section);
        }
        made.raw.push_str(&result(passed, failed, ignored));
        vec![own]
    }

    /// Every test is in the output, in the total or in the line about unfinished runs,
    /// however the runs follow one another, wherever one is cut off and whatever a test
    /// prints or starts, from one pipe or two, with `-q` or without.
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
        let (mut compared, mut succeeded) = (0, 0);
        for case in 0..24000 {
            let (quiet, merged) = (case & 1 > 0, case & 2 > 0);
            let mut made = Made {
                quiet,
                borders: merged && !quiet,
                noise: case & 4 > 0,
                success: true,
                ..Made::default()
            };
            let mut results = Vec::new();
            for program in 0..1 + random(4) {
                if made.borders {
                    let at = format!("     Running tests/p{program}.rs (target/p-1)\n");
                    made.raw.push_str(&at);
                }
                let cut = made.cut.len();
                let of_program = add_run(&mut random, &mut made, &[], quiet);
                let whole = !made.cut[cut..].iter().any(|run| !run.0);
                let failed = if whole {
                    of_program[0][1] > 0
                } else {
                    // `abort()` or `exit(0)`
                    random(2) == 0
                };
                // Where Cargo names the program, what its tests start is not in the total
                // even if it was cut off
                if whole || !made.borders {
                    results.extend(of_program);
                }
                if failed {
                    made.success = false;
                    if merged {
                        let line = "error: test failed, to rerun pass `--lib`\n";
                        made.raw.push_str(line);
                    }
                }
            }
            // `trm` ends an unfinished line before its own
            if !made.raw.ends_with('\n') {
                made.raw.push('\n');
            }
            let args = if quiet { "test -q" } else { "test" };
            let raw = &made.raw;
            let pieces = [(false, raw.as_str())];
            let out = filtered(&mut filter(args, merged), &pieces, made.success);
            let context = || format!("case {case}:\n{raw}\n=>\n{out}");

            let mut rest = out.as_str();
            for text in &made.kept {
                let at = rest.find(text.as_str());
                assert!(at.is_some(), "{text:?} in {}", context());
                rest = &rest[at.unwrap_or(0) + text.len()..];
            }
            let word = if made.success { "ok" } else { "FAILED" };
            let mut lines = rest.lines().rev();
            let summary = lines
                .find(|line| line.starts_with("test result: "))
                .unwrap_or("");
            // Whose lines are whose is unknown, so is which of the two has ended
            if made.alike {
                continue;
            }
            // A program that has failures makes Cargo fail
            results.retain(|own| !made.success || own[1] == 0);
            if !results.is_empty() {
                assert!(
                    summary.starts_with(&format!("test result: {word}. ")),
                    "{}",
                    context()
                );
                let told = [" passed", " failed", " ignored"].map(|what| number(summary, what));
                let sum = results.iter().fold([0; 3], |sum: [usize; 3], own| {
                    [0, 1, 2].map(|at| sum[at] + own[at])
                });
                assert_eq!(told, sum, "{}", context());
                succeeded += usize::from(made.success);
            }

            let line = out
                .lines()
                .find(|line| line.contains(" no \"test result\" line"));
            // A run that never ended is told. One inside another run is only if that matters
            if made.cut.iter().any(|run| !run.0) {
                assert!(line.is_some(), "{}", context());
            }
            let told: Vec<_> = made
                .cut
                .iter()
                .filter(|(inner, _, [passed, ignored])| {
                    !inner || !made.success || passed + ignored > 0
                })
                .collect();
            // Which of two runs that were cut off ran a test is unknown
            let inner = made.cut.iter().any(|run| run.0) && made.cut.len() > 1;
            if made.noise || made.glued || made.success && inner {
                continue;
            }
            assert_eq!(line.is_some(), !told.is_empty(), "{}", context());
            let line = line.unwrap_or("");
            let tests: usize = told.iter().map(|run| run.1).sum();
            let begins = match (told.len(), tests) {
                (0, _) => String::new(),
                (1, 1) => "  a run of 1 test has".to_string(),
                (1, _) => format!("  a run of {tests} tests has"),
                (runs, _) => format!("  {runs} runs with {tests} tests have"),
            };
            assert!(line.starts_with(&begins), "{}", context());
            for (at, what) in [" passed", " ignored"].into_iter().enumerate() {
                let hidden: usize = told.iter().map(|run| run.2[at]).sum();
                assert_eq!(number(line, what), hidden, "{}", context());
            }
            compared += usize::from(!told.is_empty());
        }
        assert!(
            compared > 2000 && succeeded > 2000,
            "{compared} {succeeded}"
        );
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
            let out = filtered(&mut filter("test", merged), &[(false, &raw)], false);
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
        let own = "running 1 test\nfailures:\nnone\ntest a ... ok\n";
        assert_eq!(
            tested(&format!("{own}{}", result(1, 0, 0)), true),
            format!(
                "failures:\nnone\ntest a ... ok\n\n{}test result: ok. 1 passed; 0 failed\n",
                shown(1, 0, 0)
            )
        );
    }

    /// A test that starts itself again and prints what that printed: the names, the numbers
    /// and the headings are those of its own run.
    #[test]
    fn a_failing_test_can_print_a_run_of_itself() {
        let run = |printed: &str| {
            format!(
                "running 1 test\ntest a ... FAILED\n\nfailures:\n\n---- a stdout ----\n{printed}\n\nfailures:\n    a\n{}",
                result(0, 1, 0)
            )
        };
        let after = "line 1\n\nrunning 7 tests\ntest x ... ok\n\nline 2\n";
        for inner in [
            run("inner\n"),
            // With `--nocapture` there is no heading
            run("").replace("---- a stdout ----\n\n", ""),
            // Cut off before it had any result
            "running 1 test\n".to_string(),
            // Its first line follows other text
            format!("child: {}", run("inner\n")),
            // Without the empty lines
            run("inner\n").replace("\n\n", "\n"),
        ] {
            for merged in [false, true] {
                let raw = run(&format!("child failed:\n{inner}{after}"));
                let raw = format!("{raw}\nrunning 1 test\ntest b ... ok\n{}", result(1, 0, 0));
                let own = raw.find("failures:").unwrap();
                let end = raw.rfind("    a\n").unwrap() + "    a\n\n".len();
                assert_eq!(
                    filtered(&mut filter("test", merged), &[(false, &raw)], false),
                    format!(
                        "test a ... FAILED\n{}test result: FAILED. 1 passed; 1 failed\n",
                        &raw[own..end]
                    ),
                    "{inner}"
                );
            }
        }
    }

    /// Then the names do not tell where the failures end, but the line after the result does.
    #[test]
    fn a_failing_test_can_print_a_part_of_a_run_of_itself() {
        let heading = "\nrunning 1 test\ntest a ... FAILED\n\nfailures:\n\n---- a stdout ----\n";
        let passed = format!("child: running 2 tests\n{}more\n", result(2, 0, 0));
        let more = "line 1\n\nrunning 7 tests\ntest x ... ok\n\nline 2\n";
        let last = format!("\nrunning 1 test\ntest c ... ok\n{}", result(1, 0, 0));
        let error = "error: test failed, to rerun pass `--lib`\n";
        // With as many tests as its own run, the numbers do not tell them apart either
        let same = heading.replace("running 1 test\n", "running 2 tests\n");
        let printed = [
            (heading, more),
            (&same, more),
            (&same, "killed\n"),
            ("---- a stdout ----\n", more),
            (&passed, more),
        ];
        for (printed, after) in printed {
            let section =
                format!("failures:\n\n---- a stdout ----\n{printed}{after}\n\nfailures:\n    a\n");
            for (merged, border) in [(false, ""), (true, error)] {
                // From two pipes this can also be a test that starts a run of itself twice
                if !merged && after == "killed\n" {
                    continue;
                }
                // The name of a test can follow what it printed
                let raw = format!(
                    "running 2 tests\ntest a ... FAILED\nlogtest b ... ok\n\n{section}{}{border}{last}{last}",
                    result(1, 1, 0)
                );
                let out = filtered(&mut filter("test", merged), &[(false, &raw)], false);
                assert!(
                    out.contains(&format!(
                        "test a ... FAILED\nlogtest b ... ok\n\n{section}\n"
                    )),
                    "{out}"
                );
                assert!(!out.contains("test c"), "{out}");
                assert!(
                    out.ends_with("\ntest result: FAILED. 3 passed; 1 failed\n"),
                    "{out}"
                );
            }
        }
        // After the last program no line is needed
        let raw = format!(
            "running 2 tests\ntest a ... FAILED\ntest b ... ok\n\nfailures:\n\n---- a stdout ----\n{same}killed\n\n\nfailures:\n    a\n{}",
            result(1, 1, 0)
        );
        let out = tested(&raw, false);
        assert!(
            out.ends_with("\ntest result: FAILED. 1 passed; 1 failed\n"),
            "{out}"
        );
        // Whole runs with as many tests, also of another Cargo, do not end them
        let again = format!("{heading}boom\n\n\nfailures:\n    a\n{}", result(0, 1, 0));
        let other = again.replace("test a", "test x").replace("- a", "- x");
        let other = other.replace("    a\n", "    x\n") + "\n" + error + &last;
        for printed in [again.repeat(2), other] {
            let section = format!(
                "failures:\n\n---- a stdout ----\n{printed}\ntest y ... ok\n\n\nfailures:\n    a\n"
            );
            for (merged, border) in [(false, ""), (true, error)] {
                let own = result(0, 1, 0);
                let raw = format!("running 1 test\ntest a ... FAILED\n\n{section}{own}{border}");
                let out = filtered(&mut filter("test", merged), &[(false, &raw)], false);
                assert!(out.contains(&section), "{out}");
                assert!(
                    out.ends_with("\ntest result: FAILED. 0 passed; 1 failed\n"),
                    "{out}"
                );
            }
        }
        // The end of a run with as many tests but other numbers does not end the failures
        let section = format!(
            "failures:\n\n---- a stdout ----\n---- a stdout ----\nchild:\n{}{last}\n\nfailures:\n    a\n",
            result(0, 2, 0)
        );
        let raw = format!(
            "running 2 tests\ntest a ... FAILED\ntest b ... ok\n\n{section}{}",
            result(1, 1, 0)
        );
        assert_eq!(
            tested(&raw, false),
            format!(
                "test a ... FAILED\n{section}{}test result: FAILED. 1 passed; 1 failed\n",
                result(1, 1, 0)
            )
        );
    }

    #[test]
    fn other_harnesses_end_a_failure_too() {
        // `wasm-bindgen-test` writes `output`, `libtest-mimic` nothing after the name, and
        // another process can write into the list
        for (heading, list) in [
            ("b output", "\n    b\n"),
            ("b", "    b\n"),
            ("b stdout", "server log: bye\n    b\n"),
            (
                "src/lib.rs - f (line 3) stdout",
                "    src/lib.rs - f (line 3)\n",
            ),
        ] {
            let section =
                format!("failures:\n\n---- {heading} ----\n    boom\n\nfailures:\n{list}");
            let raw = format!(
                "running 2 tests\ntest a ... ok\ntest b ... FAILED\n\n{section}{}\nrunning 1 test\ntest c ... ok\n{}",
                result(1, 1, 0),
                result(1, 0, 0)
            );
            assert_eq!(
                tested(&raw, false),
                format!("test b ... FAILED\n{section}\ntest result: FAILED. 2 passed; 1 failed\n")
            );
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
