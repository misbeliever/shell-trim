# Changelog

## v0.3.49 — Honest Savings and a Dashboard Agents Can Read

### Fixes

- **`trm ui` and `trm stats` no longer overstate savings.** They counted everything a command would have printed, although agents cut long results themselves. One search in a 62 MB file counted as 16.9 million tokens saved and made up 78% of a week. One call now counts for at most 64 KB of raw output, or for what it printed if that is more. Older days are corrected too, as long as their full records are kept (90 days by default), so expect lower figures: in one log, a week went from 58% to 12%.
- **Adoption appears sooner in `trm ui`.** The audit read every Claude Code log on disk, whatever the time window. It now reads only those changed in the window: 0.8 instead of 6 seconds for the last hour with 2 GB of logs. A week or more gains little.
- **Old FreePaw commands no longer count in every window.** A command saved without a time counted whenever its chat was used. It now stays out of a window that starts after a later command of the chat that has a time. In one chat, adoption in the last hour was 99% instead of 90%.
- **`trm audit` and `trm ui` say how many Codex logs they could not read.** Codex compresses its older sessions, and `trm` left them out without a word. This mostly affects windows of 30 days and more. Archived Codex chats, which were ignored too, now count.
- **Codex calls keep their model in `trm stats` and `trm ui`.** When Codex compressed or archived a chat, `trm` forgot which model had run its commands, and they moved to a row without a model. It now remembers what it had read, and it looks in the archive too. Models that were already forgotten do not come back by themselves.
- **`trm map on` no longer hides `AGENTS.md` from Claude Code.** It created a `CLAUDE.md` with only its own line, and Claude Code then read that file instead of the rules in `AGENTS.md`. Now it adds the line to `CLAUDE.md` only if Claude Code has instructions of its own in the checkout. If you used `trm map on` before, run it again: it removes a `CLAUDE.md` that holds nothing else.
- **`trm audit --json` no longer ignores `-m` and `-b`.** `-m` adds `by_model`, and `-b` adds the latest 20 bypasses as `recent_bypasses`, with the number of older ones.
- **`trm read -s` no longer prints lines twice** when one match is inside another, such as a constructor in a class of the same name.

### Removed

- **`trm export`, `trm report` and `trm inspect`.** They mostly repeated `trm stats` and `trm audit`, and a report meant for sharing could still hold a password that `trm` did not recognize. Use `trm stats --json` with `--misses` or `--recommend`, `trm audit --json`, and `trm audit -b` for the latest 20 bypasses, which now says how many older ones there are.
- **The turn-savings block of `trm stats --recommend`.** It was an estimate of how often a saved token would have been sent again, built on guesses. The repeated ranges and repeated operations stay.
- **`trm stats --window`.** Set `reread_window_secs` in the config file instead. Days that `trm stats` has already added up (older than 14 days) keep their old figures; `trm stats --misses` counts them again.
- **`trm audit --cost`.** It added up the tokens in Codex's own logs, which has nothing to do with `trm`, and it left out the sessions that Codex had compressed.
- **`trm read --head` and `--tail`.** No agent used them in 33,000 recorded reads. `trm head`, `trm tail` and `-r 1-N` do the same, and the error names them.
- **`trm pipe --summary`.** It showed the first rows of JSON and tables, so the one row that failed could be missing, and no agent used it in 84,000 recorded commands. The option is still accepted, and the input now comes back whole.
- **`trm read-mode`.** It set how files of one language are read in one checkout. No agent used it in 22,000 recorded reads. A setting made earlier has no effect any more. Use `--outline` or `--raw`, or `outline_lines` in the config file.

### Improvements

- **Agents can read every tab of `trm ui`.** Without a terminal it printed only the Overview, cut to one screen, so an agent that was shown rows of another tab could not find them. `trm ui live` now prints all rows of that tab and names the others; `overview`, `agents`, `misses`, `context` and `recommend` do the same. In a terminal, the dashboard opens on that tab.
- **A cut `trm rg` result says how to see the rest.** The last notice of a file cut at its limit now ends with `— pass --all`.
- **Shorter help.** `trm ui --help` and the help of `trm`'s other own commands print only the part about that command instead of everything. `trm --help` still prints everything.
- **Much shorter documentation.** The reference went from about 9,000 words to 1,800, with tables and diagrams in place of long paragraphs, and it no longer describes what only matters inside `trm`. `EXAMPLES.md` is gone, as the pictures show the same. The README has a new animation of the current version and a before-and-after picture, both drawn from real output by `scripts/render-demo.py`; the old animation showed a feature removed in v0.3.44. `trm --help` now lists `--all`, `--raw` and `--no-stats` for `git`, `cargo`, `swift`, `ls`, `find` and `pipe`.
- **`trm ui` and `trm stats` also show the savings on shortened output.** Most calls are exact ranges, which `trm` prints unchanged on purpose, so the share of all output says little about how well it shortens. In one week it was 12.5% of all output and 35% of what was shortened. In `--json` it is `net_pct_of_shortened`.
- **`trm audit` and `trm ui` use the times of FreePaw's commands.** FreePaw now saves when each command started. A chat used today counted all its commands as today's, however old they were, and its bypasses had no time and came last. Now a command with a time counts only in its own window, and bypasses are listed by time with those of other agents. Commands that an older FreePaw saved, or that it skipped, have no time.

## v0.3.48 — A Dashboard That Stays Live Beside Your Agent

### Fixes

- **`trm ui` keeps updating when its pane loses focus.** In terminals that report focus, 0.3.47 stopped the live figures as soon as you typed in another pane, such as that of the agent you were watching. Coming back still checks the session logs too.
- **`trm read` outlines a long file that is mostly one or two functions.** A file with fewer than three declarations was always printed whole, also a React component of 117 KB, of which Claude Code shows only the start. From 30,000 bytes on, it is now outlined with the functions inside, if there are any: JavaScript, TypeScript, Rust and Swift.
- **`trm read -s` says where else a name is declared.** `-s index` showed the function `index` and did not mention `const index = rows.length` further down. It now ends with `[trm: 'index' is also declared on line 8]`, in JavaScript, TypeScript, Rust, Swift, Go and Kotlin. It leaves out parameters, names taken out of an object or a tuple, and those after the first in `const a = 1, b = 2` and in Go's `a, b := f()`.
- **`trm map` is faster again.** It asks Git once instead of twice, which takes back most of the 10 ms that 0.3.46 added.
- **`trm stats` and `trm ui` no longer show terminal apps as agents.** Commands run without a known agent were listed under the name of the terminal, such as `rex`, `apple_terminal` or `shell`. They now share one row, `terminal`, also for older records. `--agent terminal` selects them all, and `--agent rex` still selects one.

## v0.3.47 — A Faster Dashboard That Rests When Idle

### Fixes

- **`trm ui` opens sooner and uses less CPU.** Savings appear while the session audit runs in the background. Only live statistics update on a timer. The dashboard reuses parsed commands and checks session logs when you return to Overview, Misses or the terminal. Recommendations load when you open tab 6. Automatic refreshes stop when the terminal reports loss of focus. Press `p` to pause or `r` to refresh immediately.

## v0.3.46 — New Files in the Map, Shorter Swift Errors and Functions Inside Functions

### Fixes

- **`trm map` shows new files and those in the top folder.** It listed only files that Git already tracks, so files just written were missing, and a new project got `Repo map (0 files)`. Files in the top folder, such as `README.md`, were counted but not named, and the last line still said `0 files` omitted. New files are now in the map unless Git ignores them or they are in a build folder or among installed packages (`venv`, `site-packages`). In a folder without Git, installed packages are now left out too. Files that were moved or deleted leave it at once, not when that is staged. After the folders, one row names up to 12 files of the top folder and counts the rest, and the last line says what kind of thing was left out: `Omitted: 95 symbols`. The map takes 10 to 25 ms longer, because it asks Git twice.
- **A Swift compile error no longer prints the compiler's whole command.** After the error, the newer SwiftPM prints the command that failed, a line of 5 to 7 KB and up to 90% of the output. This also happens for a missing `}` or module. `trm swift build` and `trm swift test` now show its length instead. After a crash of the compiler, where no line of a file is named, the command stays.
- **`trm pipe --logs` no longer takes `0 tests failed` for an error.** At the start of a line, `0 tests failed`, `no tests failed` and `without any errors` were shown with the lines around them. This was new in 0.3.45 and hid nothing.
- **Functions inside one large function are listed and found.** In a file that is mostly one function, such as a React component, the outline had one row for all of it, and `-s` found nothing in it. In JavaScript, TypeScript, Rust and Swift, the outline now also lists the functions in one that takes up at least half of the file and 200 lines. If no other declaration has the name, `-s NAME` now also finds most functions, classes and types declared inside a function. For a variable there it still names the lines. `trm read` without options still shows the whole file if it has fewer than three outer declarations. In a sample of 549 such JavaScript and TypeScript functions, `-s` found 8 before and 437 now.

## v0.3.45 — Errors in the Middle of a Log and Repairs After 0.3.44

### Fixes

Version 0.3.44 took away more than it said. These things work again:

- **`trm pipe --logs` shows errors from the middle of a long log.** 0.3.44 kept only the first and last 60 lines, so a build with its one error between them looked as if nothing had failed. Up to 120 lines from between them are now shown as well: errors with the lines around them, then warnings. Each gap counts the lines left out and those among them that look like errors. Compared with 0.3.43, a compiler error or a stack trace keeps the lines that name the place, `segmentation fault`, `not found`, `Killed` or `CRITICAL` are recognised too, and names such as `testThrowsError` no longer push the real error out. Of 321 real logs with an error in the middle, 0.3.43 showed one in 295, 0.3.44 in 116, and now all do. Output of such logs is about 75% longer than in 0.3.44, and about half of the input. One stray NUL byte no longer makes a log appear whole.
- **`trm read -s NAME` finds names that come after parentheses.** 0.3.44 had no entry for `__declspec(dllexport) int add(int a)`, `struct alignas(16) Vec`, `static STACK_OF(X) *name()`, `void (*signal(int sig))(int)`, C# methods that return a tuple, Kotlin's `fun (Int).twice()` or Rust's `impl<F: Fn(i32)> Pool<F>`. Later parts of an Objective-C method name, categories, names typed with parentheses (`fn run()`, `parse(int`) and Markdown headings in other letter case are found again, too.
- **`trm read -s` says where a name is if no declaration has it.** Outlines list constants since 0.3.44, but `-s MAX_RETRIES` only said that it has no entry. The message now names the lines the word is on, for each name of a list.
- **`trm cargo test` gives ignored tests one line per reason.** 0.3.44 listed each of them on every run.
- **`trm cargo test` leaves out test programs without a test to run.** `trm cargo test NAME` printed an empty result for each of them. The last line counts them and the tests that the name filtered out.
- **After a crash, tests that passed are counted, not listed.** In a crate with 400 tests, `trm cargo test` printed 400 lines after the error. `trm swift test` did the same, and no longer named the test that crashed; it now shows the lines of the tests that started and did not end. Up to 10 lines are still shown as they are.
- **`trm find` no longer fills its list with paths from build folders.** For `trm find . -name 'README*'` in a project with 3 of its own and 150 in `.build`, it printed 80 paths. It now shows the 3 and says that 150 more are in `.build`, also if the command itself leaves out another such folder (`-not -path '*/node_modules/*'`). A list of up to 80 paths is complete, as before.
- **`trm grep --max-chars` keeps shortening rows after many files.** After a few dozen minified files it printed whole rows of up to 100 KB. Rows around a match (`-C 2`) had this problem before 0.3.44, too.
- **`trm read` merges equal lines in `.err`, `.stdout`, `.stderr` and rotated logs** such as `app.log.old` and `app.log.2026-12-28`.
- **The notice of `trm git log` names `trm git log -20` again,** not only the command that prints the whole history.
- **The notices of `trm pipe --logs` say `omitted` again.** Apps that show the output without the advice to use `--raw` cut it off behind that word.

### Changes

- **`trm audit` reads FreePaw's chats.** FreePaw showed up in `trm stats` and in the live events of `trm ui`, but not in adoption. It now has its own row there. `trm audit -b --agent freepaw` lists what it ran without `trm`. FreePaw does not save when a command ran, so a chat used in the chosen period counts whole, and a period given as a date leaves FreePaw out.

## v0.3.44 — Comments Kept, Real Output When Unsure and Fewer Options

### Changes

- **`trm read` no longer leaves out comments or blank lines.** Files of 81-260 lines, and longer ones without an outline, are now shown whole. This makes them about 7% longer on average, but no line can be hidden any more because it was taken for a comment. Merging equal lines of a log and cutting very long lines work as before.
- **`--aggressive` is gone.** It now prints an error that names `--outline` as the short form. `--minimal` still works and follows the rule above.
- **Merge equal lines only in logs and plain text.** `trm read` also did so in files of a type it does not know, such as PHP, CSS, HTML and CSV: four lines `$out[] = 0;` became one with `[×4]`. Only `.log`, `.txt` and `.out` files and standard input are merged now.
- **`trm stats --recommend` no longer suggests a read mode for medium files.** It compared modes by the comments they left out. `trm read-mode` still sets one, and its trial is still measured. The `Shift+R` key in `trm ui`, which only this suggestion used, is gone.
- **Reading a file again always prints it.** The experimental notes "unchanged since full read" and "lines 41-50 unchanged" are gone, and with them `trm read --delta`, `trm delta on|off|status` and the settings `delta` and `delta_ranges`. They were off by default and made up less than 1% of the savings. An agent cuts long output itself, which `trm` cannot see, so a note could stand for lines the agent never got: 12% of them in a replay of 14 days of Codex sessions.
- **`trm rg` prints only the matched lines.** `--block`, `--no-block` and the setting `rg_auto_block`, which showed whole functions around up to three matches, are gone. Showing them automatically was off by default, none of about 26,000 recorded calls used `--block`, and of 63 earlier results only 2 were followed by an edit inside the code shown. Use `trm read FILE -s SYMBOL`, `-r START-END` or `trm rg -C 5` to see more.
- **`trm read -r` stops reading at the end of the range.** It read on to the end of the file to compare it with earlier reads.
- **Statistics follow.** "Repeated lines", "Delta stubs", "rg block expansions" and their fields in `trm stats --json` and `trm export` are gone. Records of older versions still count. `trm doctor` names removed settings that are still in your config file; they do nothing and can be deleted, and so can the folders `read-delta-v2` and `read-delta-range-v2` in `~/.cache/trm` and `trm-read-delta-…` in `/tmp`.

#### When unsure, show the real output

`trm` guessed in many places what a line meant, and could hide it when the guess was wrong. It now leaves out only what it knows exactly, says so, and prints the rest as the tool did.

- **Outlines name every part of a file.** `trm read` left out top-level lines it did not know as a declaration, without a word: constants, `app.get(…)`, `describe(…)`, `if __name__ == "__main__"`, `#define`, text above the first heading. Each run of such lines now has one row with its line numbers and its first line, such as `L280-291| if __name__ == "__main__":`. This costs about 1% of what outlines save.
- **`trm read -s NAME` no longer returns other code.** If nothing declared the name, it printed a function that only mentioned it in its parameters or had it inside a longer word: `-s run` returned `fn prune()`. It now says that it has no entry for the name and lists the closest names with their lines. C and C++ functions with parentheses before the name, such as `__attribute__((noinline)) void work()`, are no longer found by name. For YAML, `-s` needs the exact key or path.
- **List every child key in YAML outlines.** Only the first eight below a key were listed, so a workflow with 40 jobs seemed to have eight.
- **An automatic outline is never longer than the file.** For a long file of very short functions it could be twice as long. `trm read` now prints the file then.
- **`trm cargo test` prints Cargo's own results.** It added all test programs up into one total. That total left out programs `trm` did not fully understand, did not say how many tests a name filter had skipped, and never came when the run was stopped. Each `running N tests` and `test result:` line is now shown as soon as Cargo prints it. Passing tests are left out only when a result counts them, so after a crash they are listed. This costs about 8 tokens per run, and about 30 for each test program in a large passing suite. With `RUST_TEST_NOCAPTURE` set, or with `-- --fail-fast`, passing tests are now left out as well; `-- --nocapture` still prints everything.
- **Show changed dependencies.** `trm cargo build` and the other Cargo commands left out lines such as `Downgrading syn v2.0.9 -> v2.0.3`.
- **`trm cargo fmt --check` keeps errors on stderr.** They were moved to stdout.
- **`trm swift test` prints each total where Swift prints it.** Totals were moved to the end, and `Executed 0 tests` was left out when another target had tests. After a crash, `trm` wrote a sentence of its own about unfinished tests. It now shows the test lines it had left out; the last ones say which tests had started. The lines `All N tests passed.` and `N of M XCTest tests ran in parallel`, which `trm` made up, are gone.
- **Show the numbered steps of a Swift build plugin.** Lines such as `[1 / 4] codegen: schema.json line 12 is broken` were taken for Swift's own progress and hidden, even when they were the only reason a build failed.
- **`trm git status` shows what Git itself prints, without its hints.** The old summary was built from Git's short form and lost what that form does not say: the commit of a detached `HEAD`, how far a rebase is, new commits together with changed files in a submodule. This costs about 30 tokens per call. Long lists are no longer cut, so a status with hundreds of files is as long as Git's own. With any argument, status is Git's own.
- **`trm git log` always says what it leaves out.** With 20 commits or fewer it did not mention that author and date were missing. `git log -5` is now Git's own output, too.
- **Name both files when `trm git diff` compares two different ones.** `git diff --no-index old.txt new.txt` showed only `new.txt`. A changed symbolic link can now be told from a changed file.
- **Show what Git printed before it failed.** `trm git log` showed only the error.
- **`trm find` no longer hides paths because of a folder's name.** It left out folders called `target`, `dist`, `node_modules` and the like, unless it could tell from the search that you wanted them. That hid real source folders such as `src/target`, and `trm find . -name '*.pyc'` could print nothing but a notice. Paths are still grouped by folder and a list is still cut at 80, build and git folders first. Broad searches in projects with such folders print more than before, up to about 2,000 tokens.
- **`trm ls -l` says what it leaves out.** Permissions, owners and dates disappeared without a word, so a private key that everyone can read looked like any other file. A folder that contains a pipe or a socket is printed as `ls` prints it.
- **`trm map` lists every file that Git tracks.** Tracked files in folders called `dist`, `target` and the like were missing. They now come last.
- **`trm rg` keeps the indentation of matched lines.** Without it, nesting in YAML and Python was lost and a copied line did not match the file. Output is about 10% longer.
- **`trm rg` names files over the total limit with their folder.** The note could read `mod.rs (9), mod.rs (9), mod.rs (9)`.
- **`trm rg` says when a cut line may lack its match.** That can happen in very long lines with `-w`. A pattern that begins with `.*` now shows the text that was searched for.
- **`trm grep` prints a long row whole when it cannot tell where the file name ends.** It could cut the end off a message such as `Binary file … matches`.
- **`trm pipe --logs` keeps the first and last lines and counts the rest.** It picked lines from the middle by words such as `error`, and said `showing 1 of 1 distinct error/warn lines` while a segmentation fault was left out.
- **`trm pipe` prints input that holds a NUL byte.** One such byte near the start replaced everything with `binary stdin — skipped`.

## v0.3.43 — Exact Reads, Complete Outlines and Safer Exports

### Fixes

- **Show the size of every file in `trm ls -l`.** Files under 1 KB had none, so an empty file looked like one of 900 bytes, and 2,047 bytes were shown as `1K`. Each file now has the size `ls` prints, such as `empty.json (0), two.json (2047)`.
- **End when the tool ends.** When a test or build script left a server running, `trm cargo test` and `trm swift test` waited for it, forever if it never stopped, and printed no total. `trm` now finishes a moment after the tool, and a line on stderr says that a process is still running. This holds for every command `trm` shortens.
- **Stop the tool when `trm` is stopped.** SIGTERM, SIGINT or SIGHUP sent to `trm` alone left `cargo`, `swift`, `rg`, `grep`, `find` or `cat` running. The signal now reaches the tool, and `trm` ends with it at once.
- **Keep a saved stderr complete.** `trm cargo build 2> build.log` and `trm cargo build 2>&1 >/dev/null | grep …` left out progress lines. `cargo` and `swift` output is now exact when stderr goes to a file or to another command.
- **Give exact output to commands in `csh` and `tcsh`.** `trm git diff | git apply` got a trimmed patch there.
- **Accept arguments that are not UTF-8.** `trm` crashed on them. Wrapped tools now get them unchanged; `trm`'s own commands print an error.
- **Count Swift test runs that begin or end after a very long line.** With more than 64 KB before it on the same line, the start or the total of a run was missed, so `trm swift test` could say wrongly that a run had no total, or not say it.
- **Run `find` as typed when `-o` or `-a` directly follows `-maxdepth`, `-mindepth`, `-xdev` or `-mount`.** `trm find . -maxdepth 2 -o -name y` failed.
- **Do not send control characters in file names to a terminal** with `trm ls`. `ls` prints `?` for them there.
- **Run `git`, `cargo`, `swift` and `swiftc` without arguments as the tool does.** `trm git` printed the help of `trm` with exit status 0.
- **Take `--help` in `trm doctor`, `trm delta` and `trm read-mode`.** `trm doctor` now refuses arguments it does not know, and errors of `trm grep` are no longer labelled `trm rg`.
- **Name an unfinished cherry-pick or revert between two of its commits.** After a conflict was resolved with `git commit`, `trm git status` said `clean` although more commits were waiting. In repositories with `reftable` storage it never named a cherry-pick or revert.
- **Tell what changed in a submodule.** `trm git status` printed `M lib` for untracked files too, where `git add lib` does nothing. It now says `M lib (untracked content)` or `M lib (modified content)`.
- **Say when `trm git log` leaves out messages.** If a listed commit has a body or a note, the last line now says so: ``[trm: subjects only — `trm git log -20` for whole messages]``.
- **Mark notes in `trm git log -5`.** A Git note was printed as if it were the end of the commit message. It now follows `Notes:`. With `log.mailmap` off, authors have the name `git log` prints.
- **Name commands that work as printed.** The notices of `trm git status` and `trm git log` with arguments held `…` in place of them; run as printed, the status command could report a clean tree. The command for a cut diff printed nothing for a file in a submodule with uncommitted changes, and was missing for a diff against `/dev/null`.
- **Keep text that only looks like a diff in `trm git show`.** Header lines of a patch file shown by its hash or a tag, and such lines in tag messages, were rewritten or left out.
- **Keep the output of an external diff program apart from the file before it.** After a file with only a new mode or name, its changes appeared under that file's name.
- **Print what the options and settings ask for.** `trm git diff` and `trm git show` ignored `--full-index`, `--abbrev` and `--combined-all-paths`, and `trm git status` ignored `status.submoduleSummary`; these now run as Git itself. File names that are not UTF-8 are no longer changed in `trm git status`.
- **Leave out lockfiles in folders with accented names**, and files renamed to a lockfile with `--no-prefix`. Git writes these names in another way, so the lockfile was printed like any other file.
- **Limit the size of `trm rg --block`.** Only lines were counted, so a match of 10 bytes in a minified file could print 800 KB, also with `rg_auto_block = true`. Blocks now stay within 120 lines and 12 KB together; where the first one alone is larger, the matched lines are shown.
- **Keep the end of matched lines in `trm rg`.** Blanks at the end of a line were cut without a word, so a search for `\s+$` showed clean lines. Only spaces and tabs at the start are left out now, and a line of nothing but blanks stays as it is.
- **Print each line once in `trm rg --block`, and count only what is missing.** Blocks that overlap are now one, such as `[L14-L40] (match L22, L32)`. `+2 more matches` no longer counts matches that were already shown.
- **Show the blocks that fit, and say why there is none.** Three functions of 48 lines showed no block at all, and a match on the first line of a file with a byte-order mark was refused. When `--block` cannot be applied, the reason is now the real one, such as `lat.rs is not UTF-8`.
- **Keep the match in view when `trm grep` cuts a long line.** With `--max-chars`, which the hooks add, a row is now cut around its first match, also when you search for a regular expression, and the file name and line number stay. Where the match cannot be found, the row stays whole. Indentation that is left out is now counted, and no longer lets a longer line through.
- **Keep the order of `--sort` in `trm rg -l` and `--files` on a terminal.** Files were grouped by folder, so the newest ones could be among those left out. The notice of a cut list now also counts folders that are partly shown, where it could say `across 0 dirs`.
- **Keep the empty line above a binary file's message** in `trm rg` on a terminal, as `rg` prints it.
- **Match each run of `trm cargo test` with its own result.** 0.3.42 compared sums over all test programs, which could be wrong both ways. A passing test that prints `test x ... ok` or `...` itself no longer brings a line about missing tests, nor does `-- --color=always`. A test program that ends before any test finishes, as with `exit(0)`, is now told even when others passed: `a run of 3 tests has no "test result" line`. Lines that look like a result but have another number of tests are shown and not added to the total. Lines of a program with its own harness are shown after a run that was cut off too, when both streams go to one place. When Cargo's configuration sets `term.quiet`, the marks and the result of each program stand next to the total; with `-q`, `--format=terse` or `CARGO_TERM_QUIET=true` they are only counted.
- **Count skipped Swift tests.** In `trm swift test`, tests skipped in one target hid that tests of another had no total, or made the number too low. A run that ends before its first test is now told as well.
- **Show what Swift tests print.** Lines such as `[2/5] connecting` or `Executed 5 tests, with 2 failures in my runner` were taken for SwiftPM's own once the tests ran.
- **Say how many XCTest tests ran with `--parallel`**, such as `11 of 11 XCTest tests ran in parallel`. Swift prints no total there, so the output could read as if none had.
- **Do not print `Tests passed.` when no test ran.** `trm swift test --filter` did for a name that matches nothing, next to Swift's own warning.
- **Count a failing test once when it runs its own test program again.** `trm cargo test` counted the inner result as well, so one failure read `2 failed`, and hid lines of the failure text after it. The text is now whole.
- **Show what tests print in `trm cargo test`, also when it looks like the test harness.** A printed `running 3 tests`, a result with as many tests as the run, `....` or `i 5` could be hidden and counted, and a passing run could end with `FAILED`. The total now says `ok` whenever Cargo succeeds.
- **Keep failures of other test harnesses in the total.** With `--no-fail-fast`, a harness that heads its failures as `---- name output ----` made `trm cargo test` lose the results before the last one.
- **Show the commands that `cargo -v` asks for.** `trm cargo build -v`, `check -v` and `test -v` hid them without a word.
- **Notice `RUST_TEST_NOCAPTURE` in Cargo's configuration.** When a `.cargo/config.toml` or `--config` sets it, `trm cargo test` prints Cargo's own output, as it does for the environment variable. So do runs with `-- --fail-fast`.
- **Keep option values out of the statistics log.** The first argument of `trm cargo` was logged as the subcommand, even one such as `--config=registries.x.token=...`. Only a plain subcommand is recorded now, anything else as `cargo:other`.
- **Shorten `trm cargo t`, `trm cargo +nightly test` and `trm cargo --locked test`** as `trm cargo test`. `--raw` and the other flags of `trm` at the end work for them too.
- **Keep empty lines in Swift failure messages.** Without them, two different strings in `trm swift test` could look the same.
- **Say why a Swift build failed.** When no line says `error:`, the last hidden progress lines now follow; `trm swift build` could fail without any output. Numbered steps of a build tool, such as `[2/3] schema has no field id`, are shown.
- **Name the Swift tests that did not finish.** After a crash, the line about a run without a total ends with up to five names, such as `not finished: -[AppTests.Login testToken]`. It also names one that had recorded an issue before it crashed.
- **Match each Swift total with its own run.** A printed line such as `Executed 9 tests, with 0 failures` closed the run, so a crash after it was not told and a false total was shown. A test whose name holds a line break is now counted.
- **Shorten Swift Testing output where the SF Pro font is installed**, and hide four more progress lines of SwiftPM 6.4.
- **Read quotes inside `"$(…)"` in shell scripts as the shell does.** After `msg="$(echo "it's here")"`, a default `trm read` could leave out lines of a later string that start with `#`. Where shells read a quote differently, the rest of the file is shown as written.
- **Do not cut shell expansions and zsh patterns at `#`.** `--aggressive` printed `line=${line%% #*}` as `line=${line%%`, and cut `.zcompdump(#qN.mh+24)`.
- **Read Swift regex literals.** A `/*` in `/\/*$/` or `#/^src/*$/#` hid all later functions from outlines and `-s`, and `--aggressive` cut a `//` in one as a comment.
- **See a JavaScript regex after `else`, `throw`, `export default` and a comparing `>`.** A backtick or quote in one hid lines of a later template string, or the closing brace of a function in `-s`.
- **Keep JSX text with slashes.** `--aggressive` printed `<p>See a // b</p>` as `<p>See a`. A line of text such as `/* note */` between tags was left out in both modes. A real comment beside a tag now stays too.
- **Show lines as the file has them.** Default reads removed trailing spaces, such as Markdown's line breaks, CRLF line endings, and blank lines at the start and end, without a word. Shown lines are now exact, and every line left out is counted.
- **Say when `-s` cannot look.** `trm read a.sh -s foo` said that `foo` was not found, although `trm` has no outline for shell files. It now says so, and in other files that the name is not in the outline.
- **Keep TOML strings such as `'C:\'` or `"""a""""` and fish strings with `\'` whole.** `--aggressive` could cut the line at a `#` in a later string. fish files now keep all their comments.
- **Keep the text after a multi-line field of a Python f-string.** `--aggressive` cut `} # items"` to `}`.
- **Leave a space where a block comment was.** `--aggressive` printed `return/* x */0;` as `return0;`.
- **Show comments that a compiler acts on.** Go directives such as `//go:embed`, the C code above `import "C"`, `// swift-tools-version`, `// @ts-ignore` and `# syntax=` at the top of a Dockerfile were left out as comments.
- **Print commands that work for paths with spaces.** The hints of `trm read` now quote the path, and `trm read -- FILE` takes what follows `--` as paths.
- **Read nested Python strings with the same triple quotes.** Python 3.12 allows `f"""{g("""#fff""")}"""`; an outline and `trm read -s` lost the functions after it. A form feed before `def` no longer counts as indentation.
- **Show type aliases, typedefs and statics to their end.** `trm read -s` printed only the first line of a `type`, `typealias` or `static` over several lines, as if it were all.
- **Keep Objective-C classes whole.** `trm read -s` cut an `@interface`, `@implementation` or `@protocol` at its first `;` or method. They now end at `@end`, and methods written `-(void)run` are listed.
- **List the C, C++, Java and C# declarations that outlines left out.** Methods with `throws` or `where` on the next line, one-line methods, constructors with initializers, `typedef`, `union`, and C# records and `=>` methods were missing from outlines, `-s` and `trm map`.
- **Do not lose C functions after an `#ifdef`.** When both branches opened a brace, the functions after them were missing from the outline.
- **Include what stands above a C-like name.** `trm read -s` left out `template <…>`, C# attributes and a return type on its own line.
- **End a Kotlin class without a body at its own line.** It took in the next class. `object` and `fun f() = …` are now listed as well.
- **List each type of a Go `type ( … )` group**, in outlines, with `-s` and in `trm map`.
- **List more JavaScript and TypeScript functions**, such as `function ()` with a space, `async* name()`, methods named `return` and functions held by class fields. An import over several lines now has the right range and module name.
- **List Rust unions and items behind an attribute on the same line**, such as `#[test] fn one()`.
- **Read Markdown headings as Markdown does.** A `# comment` in indented code, front matter or an HTML comment counted as a heading and cut the section that `trm read -s` printed. Headings underlined with `===` or `---`, and levels 5 and 6, are now listed.
- **Take the level of a JSON key from its brackets.** Files indented with tabs left out the third level but showed the fourth, files indented by four spaces showed one level, and a string in an array could be taken for a key. Outlines now list the two outer levels for every indentation.
- **Return every field of a Bash call from the Claude Code hook.** It sent back only the command, and Claude Code replaces the whole input with that, so a rewritten call lost its timeout, `run_in_background` and description.
- **Rewrite only commands that `trm` shortens.** The hooks also rewrote `cat`, `head`, `tail`, `sed`, `swiftc` and forms such as `rg --json`, `ls -t`, `git diff --color` or `cargo test -- --nocapture`, which `trm` only passes on. That saved nothing, broke options of a shell alias such as `ls=eza`, and cost a notice in Antigravity. `cargo fmt --check`, whose diffs `trm` leaves out, is now rewritten; in Claude Code's Auto mode it stays as written when it stands alone.
- **Show ripgrep's help for `trm rg --help` and `-h`.** They printed `trm`'s own help, also when the hook had added `trm`.
- **Rewrite `git -C <dir> diff`, `show` and `log` in Claude Code's Auto mode**, like the same commands without `-C`.
- **Take a quoted `~` as a name in `trm cat`, `head`, `tail` and `sed`.** `cat '~/notes'` opened the file in the home folder, where the real tool opens one in a folder called `~`.
- **Give rule files back as they were.** `trm uninstall` and `trm map off` could remove indentation below the block, add an empty line, change the end of the file or delete an empty file.
- **Install into rule files with code blocks in lists.** `trm install` refused a file with a list item that starts a code block and called the block unclosed. An empty Cursor rule file now gets its front matter.
- **Handle every agent when one file is bad.** `trm install` and `trm uninstall` stopped at the first file they could not edit. They now do the rest, name each problem and exit with 1. `--dry-run` also reports files and folders that cannot be written.
- **Remove the hook completely, or say that it is still there.** `trm uninstall` deleted the Claude Code helper while an entry with another matcher or path still ran it, said `trm rules removed.` when `hooks.json` could not be read, and replaced a linked settings file by deleting the link.
- **Save a settings file before the first change.** `trm install --hook` lays the whole file out anew. The original is now kept beside it, and a settings file that `trm` created is removed on uninstall.
- **Follow `CODEX_HOME` and `CLAUDE_CONFIG_DIR`** in `trm install`, `trm uninstall` and `trm doctor`. The rules went to the default folders, where the agent did not read them. Uninstall also removes what earlier versions wrote to `~/.codex` and `~/.claude`. `trm stats`, `trm ui` and `trm export` look for the sessions, and so the models, in these folders too.
- **Call a hook active in `trm doctor` only when it can run.** A missing or changed helper, `disableAllHooks`, another matcher or any text `trm-rewrite` in `hooks.json` passed as fine. So did a hook when no `trm` is on `PATH`. `trm install --hook` now replaces an entry whose program is gone, such as `/old/bin/trm hook claude`.
- **Count only what `trm` shortens, on both sides of `trm audit`.** Runs such as `trm git status -s`, `trm cargo run` or `trm rg --raw` counted as adoption, and `swiftc`, `rg --files`, `git diff --color` or `cargo test -- --nocapture` as bypasses, although `trm` prints them unchanged. Native `git show`, `git -C dir diff` and `cargo fmt --check`, which it does shorten, were in no count. Adoption figures can change.
- **Start MCP servers exactly as they are configured.** `trm audit --probe-mcp` read Codex's `config.toml` line by line, so it could start a server with missing arguments, without its environment, or with the command of another server. An entry that `trm` does not fully understand is now listed as `skipped` with the reason and never started.
- **Fill in `${NAME}` and `${NAME:-default}` for Claude Code's MCP servers** when they are measured. A server whose variable is not set is skipped.
- **Measure all tools of an MCP server.** Only the first page of a long list was counted. A list that does not end within three seconds, also because the server stops reading, now gives no figure.
- **List the MCP servers that `claude mcp add` saves for one folder.** `--probe-mcp` starts them in that folder.
- **Do not crash on a command that starts with a redirect.** One call such as `>a=b rg foo` in a transcript stopped `trm audit`, `trm export` and `trm ui`.
- **Read quotes, assignments and redirects as the shell does.** `trm audit` missed `RUSTFLAGS="-D warnings" cargo test` and `git diff>p.patch`, and quotes inside `"$(…)"` made it invent or lose commands.
- **Count each command of a transcript once.** Pi calls next to other tool calls, forked Codex sessions and the progress rows of Claude's subagents counted twice or more. Pi commands over 4,096 bytes were missing.
- **Read more forms of Codex and Antigravity commands.** Codex's `shell` and `local_shell_call` formats, scripts with `{"cmd": …}` or `{cmd : …}`, and Antigravity commands encoded twice were missing. `cmd:` in a comment or a string of a script no longer counts.
- **Follow `CODEX_HOME` and `CLAUDE_CONFIG_DIR` in every audit.** Only `trm audit --cost` did, and only for Codex.
- **Read transcripts past bytes that are not UTF-8.** `trm audit --cost` stopped at the first one and left out the rest of the file.
- **Audit long command lines quickly.** A line of 4,000 commands took 4.7 seconds, and longer ones appeared to hang.
- **Read skill descriptions over several lines.** `trm audit --context` also took the name from nested keys, and charged manual skills whose flag had quotes or a comment.
- **Refuse an unknown name in `trm audit --agent`.** It reported zero commands, as if that agent had no history.
- **Do not shorten a path beside the home folder to `~…`** in `trm audit --context`.
- **Do not merge log lines that differ only in bytes that are not UTF-8.** `trm pipe --logs` showed `caf\xe9` and `caf\xe8` as one repeated line. Lines are now compared and printed byte for byte.
- **Count commands beside a substitution that holds the word `case`.** `trm audit` left out the whole line for an unquoted `$(rg case src)`. Now only a real `case` statement in `$(…)` does that.
- **Follow settings written below a table that `trm` added.** After `trm delta on`, a line such as `history_days = 0` or `rg_max_total = 100` at the end of the config had no effect, so full records were still deleted after 90 days. Flat names now count below `[read]`, `[rg]` and `[stats]`. A line about history that `trm` does not understand, or a config that cannot be read, deletes nothing for its age, and if `history_days` is given twice the longer time counts.
- **Say in `trm doctor` what a config does not do.** It printed `[ok ]` for files that were ignored. It now lists the lines without effect, or why the file cannot be read, and names the telemetry log in use when `TRM_LOG_PATH` or `TRM_TELEMETRY_DIR` is set. A byte order mark at the start of the config no longer hides its first setting.
- **Show the last seven days in the dashboard's `7d` bars whatever the window.** The default 24h view showed six empty days. The bars now also subtract tokens wasted on repeated reads, as the total beside them does.
- **Always show the window and the pause in `trm ui`.** At 80 columns neither was visible, and some figures were cut. The dashboard now fits screens down to 20x6, also with Chinese, Japanese and Korean names or emoji, and follows `NO_COLOR`. `[q] quit` always stays, and the cards are shown only where every figure fits; between about 93 and 115 columns their borders broke.
- **Take every key in `trm ui`.** Keys that arrived together were lost, so the mouse wheel did not scroll and held arrows skipped. Scrolling stops at the end, and every part of the Recommend tab can be reached. A message about an applied recommendation goes away with the next key.
- **Give the terminal back when `trm ui` is ended by a signal**, such as `kill` or `timeout`. It stayed without echo and without a cursor.
- **Refuse a window that `trm ui` does not have.** `trm ui -s 2d` silently showed 24 hours.
- **Mask more secrets in `trm export --with-text`.** `PGPASSWORD=`, `MYSQL_PWD=`, `TOKEN=`, `SECRET=` and similar names were written in full, and so were `--password …`, `"password": …` in JSON, `X-Api-Key: …` and other headers, `curl -u user:password`, passwords in URLs, and the rest of a value after an escaped quote. A value is now masked up to the end of its shell word, such as `PASSWORD='it'\''s-secret'` or `"PASSWORD=a b"`, and where that end is not certain, the rest of the command is masked.
- **Say how many rows a list leaves out.** `trm stats --misses` and `--recommend` cut their lists without a word, and `trm inspect` hid all but eight rows of a table; it now prints them all.
- **Add the requested groups to `trm stats --json`.** `-a`, `-m`, `-l`, `--misses` and `--recommend` had no effect with it.
- **Never let a stopped `trm stats` block other commands.** After Ctrl+Z in a report, every other `trm` command printed its output but did not end. A command now waits at most 0.2 seconds.
- **Write no telemetry into the current folder.** Without `HOME`, or with an empty one, `trm` put its log into the project. It now records nothing then.
- **Delete the saved model names with `trm stats --reset`.** They held session ids and transcript paths. A damaged copy of that file no longer makes `trm stats` crash.
- **Correct small errors in reports.** The map recommendation no longer takes the start of the window for the start of a session, an unknown model no longer repeats its agent's recommendation, `<synthetic>` is not listed as a model, the anonymous export names reads and searches as such, and figures no longer read `1000.0K`.

## v0.3.42 — Complete Test Totals and Whole Python Functions

### Fixes

- **Shorten a search of a file that quotes ripgrep.** `trm rg` in one file or standard input printed every row, and did not apply `--max` or `--block`, when a match held the text of ripgrep's own message about a binary file, as a log of an earlier search does. A line is now taken for that message only if the file it names exists. New in 0.3.41.
- **Print and measure `trm rg` on a terminal as `rg` does there.** `rg` names a file once above its rows on a terminal, but `trm` printed small results with the name in every row and measured its savings against that form, so `trm stats` counted some longer results as savings. Piped searches, as agents run them, were right.
- **Show every day in the dashboard's 7-day bars.** With `history_days` below 7, days whose single records were already deleted looked empty, although the sums counted them.
- **Stop reading at the end of a filtered range.** `trm read --minimal -r 1-3`, or `--aggressive`, read the whole input since 0.3.41, so it never returned on a stream without an end and took 1.5 GB for a 420 MB file. It now reads on only while a comment or docstring that began in the range is open, up to about twice the lines needed.
- **Name a file in the command for a diff cut in several files.** It held the placeholder `FILE` and printed nothing when run as it stood. It now shows one of the cut files, and a lockfile only if there is nothing else.
- **Count only what `trm` would shorten as a bypass.** `trm audit` counted Git commands that `trm` prints as Git does, such as `git status -v`, `git log -p` and `git diff --raw`. For `status`, `log` and `diff` it now asks the same question as the hook.
- **Keep the output that `cargo test -- --nocapture` asks for.** With stdout and stderr captured apart, a line a test printed could be taken for one of Cargo's: a printed `test result: ok. 9 passed; 0 failed` disappeared and was added to the total. Such runs, and those with `--show-output` or `RUST_TEST_NOCAPTURE`, are now always Cargo's own output, as they already were with both streams in one pipe.
- **Tell the tests of a run that ended without a result.** When a test ended its whole program, as `abort()` does, `trm cargo test` hid the tests that had passed before it, and with other test programs the total looked complete: `2 passed` where four had. A line after the total now says so: `without a "test result" line: 2 passed`. `trm swift test` printed the total of one suite as that of the whole run after a crash, and now says `4 XCTest tests began in a run without a total`.
- **Print the total of every XCTest target.** With several test targets, `trm swift test` showed only the last total, so `0 failures` could stand after a run with a failure.
- **Show a line that a program begins with `running`.** `trm cargo test` hid lines such as `running integration tests`. Now only the test harness's own `running 3 tests` is hidden, and lines such as `test parse ... ok` only after one.
- **Keep Python functions whole around statements of several lines.** An outline or `trm read -s` ended a function at a line inside brackets, a string or a `\` continuation that began at the left margin, and some nested f-strings hid the functions after them. On the Python standard library, all 268,900 functions and classes of versions 3.12 to 3.15 now have the lines Python's own parser gives them; 460 were wrong or missing. The first function of a file that starts with a byte-order mark is no longer missing, and Git's conflict markers do not end a function.
- **Keep an empty line between several ranges.** `trm read F -r 9-9 -r 1-1` left it out after a last line without a newline.

## v0.3.41 — Matches in View and Safer Reads

### Changes

- **Name the command that shows a cut diff in full.** The notice in `trm git diff` and `trm git show` said to "pass --all or --raw". Where the Claude Code hook had added `trm`, Claude had typed plain `git`, and `git diff --all` prints nothing while `git show --all` prints other commits. The last line now gives the whole command, such as ``[trm: diff cut — full: `trm git --all show HEAD~1 -- ':(top,literal)src/a.rs'`]``, which works from any folder of the repository. Where git would pick other commits or files with a path added, as in `git show -3`, it names the same command without one. A file under a folder whose name ends in ` b` keeps its whole path.
- **Take `--all` in `trm read`.** It prints the whole file, as `--raw` does. It was an unknown option.
- **Give ignored tests one line per reason in `trm cargo test`.** Tests with `#[ignore = "reason"]` were listed one by one on every run, while those without a reason were only counted. The reasons now follow the result, such as `  10 ignored: requires macOS sandbox-exec`; `--raw` names the tests.
- **Send Antigravity to its own `read_file` for long ranges.** It cuts the middle out of shell output over about 10 KB, so a wide `trm read -r` arrived with a hole. Its rules now ask for `read_file` above 200 lines. Run `trm install` to update them.
- **Stop recommending `delta`.** `trm stats --recommend` and the dashboard suggested turning on unchanged-read stubs, but `trm` cannot see when an agent cut its output, so a stub can stand for a file the agent never got.
- **Print `trm rg` rows as `rg` does.** They were indented, had a space after the line number, and named the file even when only one was searched, so a third of the results were longer than `rg`'s. They now read `12:text` under one `path (count)` line, or alone when `rg` names no file. In 413 searches agents had run, this took 12% fewer tokens. Line numbers are still added when you leave out `-n`.

### Fixes

- **Keep comments beside code in default reads.** `trm read` of a file with 81-260 lines, and `--minimal`, cut `let limit = 5; // seconds` to `let limit = 5;` with no notice, so units, version pins and warnings disappeared. Only lines that hold nothing but a comment are left out now, and those are counted in a notice, which `--max-lines` no longer cuts off. A block comment that begins or ends beside code is shown to its other end. `--aggressive` still strips comments beside code. In both, a `/*` that is never closed, such as `src/*.ts` in JSX text, no longer hides the rest of the file.
- **Print every range and symbol `trm read` is asked for.** `trm read F -r 1-2 -r 10-11` printed only lines 10-11, and `-s a -s b` only `b`. Several ranges now come in the order asked for, each under a header such as `[L1-L2]`; one range is still the exact lines alone. A pipe or standard input takes one range.
- **Never call a file "unchanged" that the agent was not shown.** With `delta = true`, a Claude Code subagent could get `[trm: unchanged since full read …]` for a file that only another agent of its session had read. Nothing is left out in Claude Code now, and reads sent to `/dev/null` or a file no longer count as shown. The setting is off by default.
- **Give exact output to commands that read it as a file.** `cat <(trm git show)`, `diff <(trm git diff) …` and, in zsh, `trm git diff > >(grep x)` and `trm git diff > a > b` got trimmed output.
- **Say when `trm git status` does not list untracked files.** With `-uno`, or `status.showUntrackedFiles` off, it said `(clean)` even with untracked files present. It now says `(no tracked changes)` and `untracked: not listed`. `-v` and `--show-stash`, whose output was dropped, run as Git itself, and with `status.showStash` on the number of stashes is shown.
- **Name the lines `--max-lines` cuts off.** `trm read -n 40` counted rows of its own output, so a notice for 50 left-out comment lines counted as one, and a 256-line file could seem to end at line 185. The notice now names the file's lines, such as `[trm: truncated 208 more lines (--max-lines 40): L49-L256 — use -r 49-256]`. A "symbol not found" notice is no longer cut off with them.
- **Keep the notices of `trm read` whole with `-c`.** It could cut `… (50 lines omitted: L4-L53)` and the `[×40]` of a repeated line, and said `[+56 chars]` where 2,800 were missing from a very long line. Long log lines that differ only at their end are no longer merged as equal.
- **Filter a range as part of its file.** `trm read --minimal -r 2-7` that began inside a heredoc or a multi-line string left out its `#` lines as comments.
- **Tell strings from comments and docstrings in Python.** A string continued with a backslash lost its lines that start with `#`. `--aggressive` left out triple-quoted arguments, such as the SQL of `execute("""…""")`, and the code after them.
- **Read more JavaScript and JSX as it is.** `/*` in text such as `image/*` or `https://a.b/*` hid all later declarations from outlines, `-s` and `trm map`; so did some regexes with `/*` in them. Text between two tags that starts with `//` was left out as a comment.
- **Name moved and quoted files in full in `trm git diff`.** A file moved to `dir b/y.txt` was called `y.txt`, as was one shown without prefixes. In `git show --remerge-diff`, a lockfile with a conflict was called skipped and then printed.
- **Keep long numbers in `trm pipe --summary`.** The id `1234567890123456789` was printed as `1234567890123456800`. JSON with a form feed between values is refused, as in other parsers.
- **Keep a failing test's output whole in `trm cargo test`.** When a test that runs `cargo test` itself failed and printed that output, some of its lines disappeared and its counts were added to the total.
- **Keep the statistics of another `TRM_HOME` apart.** `trm stats` run with `TRM_HOME` set moved the events a sandbox had saved in `/tmp` for the user's own home into the other one.
- **Keep the match in view when `trm rg` cuts a long line.** Lines were cut after 180 characters, so a match further in was not shown. They are now cut around the first match, and the characters left out are counted on both sides.
- **Measure `trm rg` against what `rg` prints.** `trm stats` counted file names and line numbers that `rg` would not have printed for the same command, which overstated the savings. New searches are measured against the command as typed; earlier records keep their figures.
- **Say when a name matches no test in `trm cargo test`.** `trm cargo test nosuchtest` ended in `ok. 0 passed; 0 failed`, like a run with nothing to test. It now adds `; 4 filtered out`.
- **Do not wait for a named pipe in `trm rg --block`.** Searching one read it a second time and never returned. The matches found are now printed.
- **Keep unusual names in `trm rg --files` on a terminal.** A name ending in a carriage return lost it, and a name made only of spaces was left out.
- **Count calls that cost more than they save in the dashboard's 7-day bars.** Only the savings of each day were added up, so a day could look good while its total was negative.

## v0.3.40 — Safer Reads and Fairer Audits

### Changes

- **Show as many matches as `--max` asks for.** `trm rg --max 30 x` still stopped at six matches per file, so it could show far fewer than 30. `--max N` now shows the first N matches and says how many it left out. `--per-file`, and a `per_file` you changed in the config, still apply. In a replay of 1,174 real `trm rg … | head -N` searches, `trm rg --max N` prints about 21% less than `head` does. Plain `trm rg` keeps its limits of 6 per file and 50 in total.
- **Stop recommending `delta_ranges`.** `trm stats --recommend` and the dashboard suggested leaving out lines a session had already read, but `trm` cannot see when an agent cut its output. In a replay of 14 days of Codex sessions, 12% of the lines it would leave out had never reached the agent. The setting still works if you turn it on; `trm delta status` now says when it is on, and `trm delta off` and the `trm stats` advice to turn delta off turn it off too. The "Repeated lines" total in `trm stats` stays, no longer says the session already had those lines, and now also counts a read that repeats only lines already printed.

### Fixes

- **Print the paths `git status` prints in `trm git status`.** In a subfolder it listed paths from the root of the repository, so `M web/x.ts` could stand for `../web/x.ts`, and an agent could open the wrong file. Paths are now relative to the current folder, or to the root with `status.relativePaths` off, as in Git. A change after a staged rename names only the new file. `--no-short`, `--no-long`, `-h` and `--help` run as Git itself; the last three listed invented file names.
- **Show every file with `trm git --all status`.** `--all` did not lift the limits of 20 or 25 files per group, and `trm git status --all` failed. Both now list everything, and a cut list names the command that does.
- **Show the build and git folders a `trm find` search asks for.** `trm find . -type d -name node_modules` and `trm find /ci/dist/app -name '*.rs'` printed only a count of hidden paths. A folder that the starting path or a `-name`, `-path` or `-regex` test names is now shown; other searches hide these folders as before. When a list is cut at 80 paths, paths outside build folders are kept first, and the notice counts folders that are only partly listed.
- **Charge each agent only for the project files it reads.** `trm audit --context` added every project rule, skill and MCP server to every agent, so six agents could show the same total. Each file now lists its readers (`read_by` in `--json`), and only those are charged. For Claude Code that includes the files its `CLAUDE.md` imports with `@path`; `CLAUDE.local.md`, `AGENTS.override.md` and instruction files above the repository are counted where an agent reads them, and Antigravity's rules only if they load at startup. `--agent` shows the same row as the full table. REFERENCE.md lists who is charged for what.
- **Show control characters in reports instead of sending them to the terminal.** A file, server or model name with escape codes could erase or forge lines in `trm audit --context`, `trm audit --bypasses`, `trm inspect`, `trm stats --misses` and `trm ui`. They are now shown as `\u{1b}` or `\n`.
- **Count Claude's subagent and slow commands correctly in `trm audit`.** Commands the hook rewrote in a subagent, and those that ran longer than a minute, were counted as bypasses. The audit now uses the session that started the subagent and looks for the logged event until the call ended. Antigravity's transcripts do not always say when that was, so its calls keep the 60-second limit.
- **Count output saved to a file as exact output in `trm audit`.** `git diff > p.patch` was a bypass and `trm git diff > p.patch` was adoption, although there is nothing to save in either. Both, and output sent to `/dev/null`, are now outside adoption; `--json` has the native ones as `saved`.
- **Correct EXAMPLES.md on whole functions in searches.** `trm rg` shows them only with `--block` or `rg_auto_block = true`, not by default for 1-3 hits.
- **Leave Claude Code's own `grep` and `find` as written.** Claude Code's shell runs its own tools for these names, and they skip ignored files. The hook replaced them with the system's, which search everything, so the real match could be cut from the output. They now run unchanged, and so does `rg` where none is installed; `/usr/bin/grep`, `/usr/bin/find` and Antigravity's commands are rewritten as before. A `trm grep` that Claude wrote itself gets no line limit. `trm audit` counts Claude's own tools as exact output (`find_own`, `rg_own` in `--json`). Run `trm install` to update the rules for Claude Code, which no longer ask to prefix `grep` and `find`.
- **List every function of a Swift protocol.** A function before a `{ get }` property took the members between them, so they were missing from the outline and `-s` said they did not exist. Rust, Swift and Go signatures are now read to their real end, which also keeps the body of a function with more than 20 lines of parameters, and stops a Go function without a body from taking the next one. Rust outlines list the items in `macro_rules! x ( … );`.
- **Pair Markdown code fences by mark and length.** A fence inside a longer one, or one of the other kind, ended the block, so `-s` could cut a section short, a `# comment` in code became a heading, and real headings went missing. Where the fences of a file do not pair up, headings found either way are shown, so a comment in code can still appear as one.
- **Read on past a file that fails.** `trm read a b c` stopped at the first file that was missing or lacked the `-s` symbol. It now reports the error, reads the others as `cat` does, and exits 1.
- **Keep C++ raw strings and C# strings whole in `trm read`.** Lines that look like comments inside `R"(…)"`, `@"…"` or `"""…"""` were dropped, and a quote in one could hide the rest of the file. These strings, with their prefixes, delimiters and `{…}` fields, are now read to their real end, also after a number such as `10'000`.
- **Give functions their own lines when strings hold code.** A function inside a multi-line string, such as a shader in a JS template, ran on to the end of the string or beyond and hid the others. C++ and C# functions whose first line opens such a string, and constructors with initializers over several lines, now keep their body in outlines and `-s`.
- **Keep a decorator with `trm read -s` when a string in it spans lines.** A `)` inside a multi-line string of a decorator, such as an Angular `template: `…`` or a Python `doc="""…"""`, made `-s Widget` start at the class line and leave out the decorator above it. Brackets are now counted with the whole file read, so strings over several lines are skipped.
- **Show what a Swift test or build plugin prints in `trm swift`.** `trm swift build` and `trm swift test` hid any line that began with one of SwiftPM's words, such as `Copy failed: resources/config.json not found`, `Fetching https://example.com/foo.git failed: 403`, `Fetching user 42 from fixture failed: timeout` or a test's own `✔ migrated 3 rows`, even when the run failed. Only lines laid out exactly as SwiftPM, XCTest (on macOS and Linux) and Swift Testing print their progress are hidden now, and dependency lines such as `Fetching <url>` only before the build starts.
- **Keep Python 3.12 f-strings whole.** Since Python 3.12 a field of an f-string can hold a string with the same quote, so `x = f"{"#"} keep"` was cut to `x = f"{"` in default reads. The fields of a one-line f-string are now read as code, format specs such as `{x:#x}` and `{y!r:>{w}}` as text, and `\{` and `\N{…}` as Python reads them. A line whose f-string trm cannot take apart, such as one with a quote in a format spec, is printed whole.
- **Read Kotlin string templates as code.** In a `.kt` file, `val s = "${a + "/*"}"` was cut to `val s = "${a + "` and opened a comment that never ended: `trm read --minimal` hid the rest of the file, the outline lost its functions, and `-s` said they did not exist. Kotlin now has its own reader: `${…}` in a string is code, `"""` strings are raw and end at the last three of a run of quotes, `$$"""…"""` strings take only `$${…}` as code, and block comments nest. Telemetry and `trm read-mode` name it `kotlin` instead of `c-like`.
- **Stop cutting Ruby, Perl, `.conf` and `.env` lines at `#`.** These files were read as shell, so default reads cut `my @tags = qw(alpha #beta gamma);` to `my @tags = qw(alpha`, and did the same to Ruby `%w[a #b]` and regexes such as `/ #(\w+)/`, with no notice. trm has no lexer for these files, so it now shows them as written, apart from blank lines: no comment is cut and no repeated line is folded. Telemetry names them `code`. Makefiles and Dockerfiles are still read as shell.
- **Give an outline of a range the file's own line numbers.** `trm read big.rs -r 101-112 --outline` counted lines from the start of the range, so `fn f26()` at line 101 showed as `L1-3`, and reading `-r 1-3` next gave the wrong code. The outline now lists the symbols that overlap the range with their real lines, including a symbol that starts before the range or ends after it, and the classes or `impl` blocks that hold them. A range inside a function also lists what is declared in it, such as a nested `fn` or `struct`, but not statements such as `} else if (…)` or `synchronized (…)`, and every YAML child key in the range is listed. The note says which lines it covers: `outline of lines 101-112 of 236`.
- **Keep SQL strings and quoted names whole in `trm read`.** Default reads of `.sql` files cut a line at `--` inside a quoted name such as `"audit--log"` or a `$$ … $$` body, and dropped lines of a string that spanned lines. A `/*` inside a string, as in `'data/*.csv'`, could hide the rest of the file. Comments are now found only outside `'…'`, `E'…'`, `"…"`, `` `…` ``, `$tag$ … $tag$` and `q'[…]'`, and every line in or across a string comes through as it is. Each line is read both as PostgreSQL and as MySQL or SQL Server would read it, and only what both take for a comment is cut: a line they read differently, such as one with `\'`, `#`, `[a--b]` or `5--3`, is printed whole, and once they disagree on where a string ends nothing more is cut. pg_dump and psql `\copy` row data up to `\.` is printed as it is, `$$` after MySQL's `DELIMITER $$` ends a statement, indented or not (a column or COPY option named `delimiter` changes nothing), and a comment that never ends hides nothing. Optimizer hints (`/*+ … */`) and MySQL `/*! … */` code stay.
- **Show all output of a failing build script in `trm cargo`.** When a `build.rs` failed, `trm cargo build` hid the lines of its output that started with a word Cargo uses, such as `Running`, `Checking`, `Compiling` or `Updating`, so `Checking for libfoo... not found` was missing from the reason for the failure. Lines a test's child process wrote to stderr were hidden the same way. Only lines laid out exactly as Cargo's own status now count as progress, and a build script's output under `--- stdout` and `--- stderr` is always shown. Even a script line laid out like Cargo's own status is shown; with `--keep-going`, the crates built after a failing script can be shown too. Cargo's `Updating git repository`, `Downloaded 3 crates`, lockfile changes such as `Updating serde v1.0.100 -> v1.0.200`, and the `Finished` line of Cargo before 1.77 are still hidden.

## v0.3.39 — Exact Output for Pipes

### Fixes

- **Give other commands exact output.** `trm rg x | wc -l` counted the shortened lines, and `trm rg x | grep y` could find nothing where there were matches. `rg`, `git`, `ls`, `find`, `cargo`, `swift` and whole-file `read` now print exactly what the real tool prints when a pipe or `$(…)` hands their output to another command, as they already did for `> file`. Output the agent reads itself is trimmed as before, and limits you ask for (`rg --max`, `read -r`) are kept. In a replay of 14 days of agent commands, 102 of 353 pipelines into a filter or counter had given a different result than the real tool. Exact output adds about 1.4% to Codex's tool output, nearly all of it from `trm rg … | head`; `trm rg --max N` stays short. Piped commands no longer count in `trm stats`, whose savings for them were not real.

## v0.3.38 — Safer Line Skipping and a Full Codex Audit

### Changes

- **Tell agents that `trm read -r` is already exact.** Codex added `--raw` or used `sed -n` for most ranges, so `trm` could not leave out lines the session already had. The installed rules now say neither is needed. Run `trm install` to update them; it adds about 11 tokens to each rule block. The note for left-out lines said `use --raw to reprint`, which taught the same habit; it now says `use -r 41-50 to reprint`, and that prints them. In 16 test runs with Codex, reads after such a note used `--raw` 14 times out of 30 before and 0 out of 31 now.
- **Show how much tool output Codex reads, and how much it cuts.** `trm audit` has a new line with the size of all Codex tool output, how many calls Codex cut to stay under its own limit, and how many tokens that hid. `trm audit --json` has the same as `codex_output`.

### Fixes

- **Print a range again when an agent asks only for lines it was already sent.** With `delta_ranges` on, such a request returned one "unchanged" line. In real Codex sessions 63% of those were asked for again within five minutes, against 28% when the lines were printed: often Codex had cut the first output, so the agent never saw them. Lines already shown are now left out only when the request also holds new ones.
- **Never leave out lines that another command reads.** In `trm read f -r 1-60 | grep x`, or `x=$(trm read …)`, lines the session had already seen were replaced by a note, so `grep` searched the note and could miss a match. Those lines were also remembered as shown when only `grep` had read them. Both are fixed for ranges and for whole files (`delta`, `delta_ranges`). Reads the agent sees itself are shortened as before.
- **Count the commands Codex runs through its saved helpers.** Codex often saves a small function once and then runs its commands with it, as in `eval(load("r"))("trm git status")`. `trm audit`, `trm export` and the dashboard saw only commands written directly in a call, so most of a Codex session was missing and its adoption looked better than it was. A helper that does more than run its argument, for example one that takes Python code, is still left out.
- **Stop calling a harmless `ls` a bypass.** `trm ls` prints a short listing just as `ls` does, so nothing is lost without it. Only long listings of one folder (`ls -l`, `ls -la`) now count, as adoption or as a bypass. The rest is counted as exact output, with `cat` and `grep`. `trm audit --json` adds `ls_exact`.

## v0.3.37 — One Scanner for Strings and Comments

### Fixes

- **Read strings and comments the same way everywhere.** Shortened reads and outlines each had their own idea of where a string or a comment ends, and each got some cases wrong. Both now use one scanner:
  - Shortened JavaScript and TypeScript files no longer lose the rest of a line after `//` in a template inside a template, such as `` `${ok ? `http://a` : b}` ``, or in a regex after `return`, such as `return /\byarn\//`.
  - Go outlines no longer stop at a raw string that ends in a backslash, such as `` `\` ``. The functions after it were missing from `--outline`, and `-s` cut the function short.
  - Swift outlines understand `#"…"#` strings and `\(…)` inside strings, so a quote or `{` in them no longer cuts a function short.
- **Leave commented-out code out of outlines.** Functions, types and imports inside `/* … */`, often examples in documentation, were listed as if they were real.

## v0.3.36 — Months of Statistics and Whole Functions in Outlines

### Changes

- **Keep months of statistics instead of days.** All records together were limited to 10 MB, which a busy setup fills in about six days, so `trm stats --since 30d` could never show a month. Records are now stored by day and kept in full for 90 days (`history_days` in the config), and each day's totals are kept for good. Older logs are moved over by the first report. An older `trm` on the same computer no longer sees records that were moved.
- **Refresh `trm ui` faster, and add a 30-day window.** The dashboard reads each finished day once instead of the whole log on every refresh. With 90 days of history a refresh takes less processor time than six days did before.
- **Shorter Claude rules.** `trm install --only claude` now writes a four-line block, about 45% shorter, in the Codex style. It drops the advice to run `trm grep <pattern> <path>`, which fails on a folder without `-r`, and says plainly not to pipe `trm` output. In A/B runs it answered as correctly as the old block and piped `trm` less often.
- **Shorter Antigravity rules.** `trm install --only agy` now writes a four-line block, about 30% shorter (686 → 480 bytes with `rg`), matching the Codex/Claude style and forbidding piped `trm` output. In a 5-task live A/B benchmark on `gemini-4-neon-medium`, it kept 5/5 correctness with 0 native bypasses and 0 piped `trm` calls (both with and without the hook), cut premature `--raw`/`--all` calls from 3 to 1, and lowered total tokens by ~4.2%.

### Fixes

- **Skip zero-savings passthrough commands in `trm hook agy`.** Antigravity prepends a notice to tool output whenever a `PreToolUse` hook rewrites `CommandLine`. Because `cat`, `head`, `tail`, and `sed -n` pass output through unchanged, `trm hook agy` now leaves them alone (still rewriting trimming commands in mixed chains such as `cat Cargo.toml && cargo test`).
- **Show line-ending changes in `trm git diff` and `trm git show`**. Trimming dropped the carriage return of CRLF lines, so a file converted between LF and CRLF showed removed and added lines that looked the same. The lines now keep it.
- **Keep text that is not UTF-8 in `trm git diff` and `trm git show`**. Bytes such as a Latin-1 `é` were replaced by `�`, so an edit copied from the diff did not match the file. A diff with such bytes is now printed whole, as Git wrote it.
- **Read JavaScript and TypeScript regexes and templates in outlines**. A regex such as `/^https?:\/\//` or `` /`/g `` was taken for a comment or an open string, and a template inside a template for the end of the outer one. `trm read -s`, `--outline`, `trm map` and `rg --block` could then cut a function short or miss the ones after it. In code without semicolons, a one-line arrow function no longer runs on into the next function.
- **Keep JavaScript and TypeScript arrow functions whole when the body starts on the next line**. After `({ title }) =>`, the braces of the parameters were taken for the body, so `trm read -s` printed only the first line. Text inside a template string, such as CSS with `;`, no longer ends a function either.
- **Stop listing JavaScript statements as methods**. `for(…) {`, `if(…) {` and `else if (…) {` one level deep appeared in outlines as if they were functions.
- **List every form of JavaScript and TypeScript method in outlines**. `#private()`, `[computed]()`, `*generator()`, `generic<T>()`, and methods or arrow functions with parameters over several lines were left out, so `-s` said they did not exist. Across 283 npm files, functions missing from the outline went from 370 of 1,937 to none.
- **Keep Python functions whole around multi-line strings**. Text at the left edge inside `"""`, such as SQL, ended the function, so `trm read -s` showed only its start. Words like `def` and `from` inside such text are no longer listed as code.
- **List C, C++ and C# functions whose `{` is on its own line**. They were missing from outlines, so `trm read` on a long C file showed little more than its structs. Functions with parameters over several lines are listed too.
- **Print only what defines a name in `trm read -s`**. `-s Config` also printed every function that takes or returns a `Config`. Those now appear only when nothing in the file defines the name. Go methods still come with their type.
- **Exit `trm ui` when there is no terminal**. With its input or output redirected it could not receive a key and ran until killed. It now prints one frame, like `trm ui --once`.

## v0.3.35 — Shorter Codex Rules and Clearer Trim Misses

### Changes

- **Shorter Codex rules.** `trm install --only codex` now tells Codex to start with trimmed output and use `--all` or `--raw` only to recover missing information. Other agents keep their existing rules.

### Fixes

- **Pass tiny intact `trm rg` results through raw**. Uncapped, unshortened `rg` matches that saved fewer than 32 bytes by grouping (such as 1–2 hits in a single log file) were still reformatted into grouped headers, which broke exact-format pipes and logged false `grouped -> raw` trim misses when polled with `--raw`. They now pass straight through as `pass`; piped `<stdin>` searches still omit the synthetic `<stdin>:` prefix.
- **Show the model alongside the agent in trim miss lists**. `trm ui` ("Possible trim misses (recent retries)") and `trm inspect` now include the resolved `provider/model` next to the agent (for example `[codex (openai/gpt-6.3-astra)]`), matching `trm stats --misses`, and omit the model when it is unknown or duplicates the agent name.
- **Keep exact pipelines intact.** The updated rules tell Codex to run exact pipelines natively. Other agents get explicit guidance for pipes such as `| head` and `| tail`. Rerun `trm install` to refresh installed rule files.

## v0.3.34 — Trimmed git -C Diffs and a Cache Cleanup

### Fixes

- **Shorten `git -C <dir> diff` and `git -C <dir> show`**. A leading `-C <dir>` made `trm git` and the hook pass these straight to Git, untrimmed. They are now shortened like the same command run inside the folder. `git -C <dir> status` and `log` still run natively.
- **Remove the unused range cache of v0.3.31**. Since v0.3.32, range reads use `~/.cache/trm/read-delta-range-v2`, and the old `read-delta-range-v1` folder, up to 4,096 small files, was left behind. The next range read now deletes it. A symbolic link in its place is left alone.

## v0.3.33 — Stable Search Results and a PATH Check in Doctor

### Fixes

- **Show the same `trm rg` result for the same search**. Parallel `rg` prints files in the order they finish, so grouped output listed, and the 50-match limit kept, a different set of files on each run, and `--block` could open different hits. Files and blocks now follow path order. A search that asks `rg` for an order with `--sort` or `--sortr` keeps it. Across five searches in local repositories, repeated runs now print identical output at the same speed.
- **Warn in `trm doctor` when more than one `trm` is on `PATH`**. An old build earlier on `PATH`, such as one in `~/.cargo/bin`, kept agents and the Claude hook on it after `brew upgrade` while `trm doctor` reported `[ok]`. Doctor now lists every copy in lookup order and says which one runs. It only looks at files and never runs them.

## v0.3.32 — Range Reads Compared with the Whole Session

### Fixes

- **Compare range reads with every range the session saw**. Delta and the "Repeated lines" count used to compare a range only with the last range read of that file, so paging back to code read two reads earlier went unnoticed. TRM now remembers up to 32 ranges per file and session, each expiring 15 minutes after it was last shown, and replaces each overlapping run with one reminder. In a 300-read benchmark this cut range output by 20–27% with no measurable change in time or memory. Older range cache entries are ignored.

## v0.3.31 — Repeated Line Measurement and Outline Fixes

### Fixes

- **Count repeated lines in `--raw` range reads**. `trm stats` shows a new "Repeated lines" row: tokens resent by range reads whose lines the session already saw from the same, unchanged file. `trm read -r … --raw` reads are now measured too (output stays exact), so the total covers explicit raw ranges such as Codex's, not only automatic ones. `trm stats --json` adds `repeated_line_reads` and `repeated_line_tokens`.
- **Show Rust `extern` blocks and `extern "C" fn` in outlines**. `unsafe extern "C" { … }` now appears as a row with its functions under it, and `pub extern "C" fn name()` is listed. Before, the block was missing and its functions looked nested under the declaration above, and `extern "C" fn` declarations were left out.
- **End JSON key ranges at their own value**. The last key in an object no longer takes in the closing brackets of the objects around it: in `package.json`, `"test": "jest"` reads as `L5` instead of `L5-6`.

## v0.3.30 — Faster Stats, Safer Installs, and Outline and Parsing Fixes

### Fixes

- **Restore the terminal when `trm ui` is left with Ctrl+C**. Ctrl+C now reaches the UI as a key instead of killing it, so the screen, cursor, and echo come back as with `q`.
- **Keep `trm pipe --summary` when output is saved to a file**. `… | trm pipe --summary > out.txt` writes the summary instead of the raw input.
- **Pass `trm find --raw` and unshortened `find` straight through**. Output streams as it arrives instead of being held in memory, and `-ok` prompts can be answered.
- **Leave `trm git status --ignored`, `--long`, and `--no-porcelain` to git**. These forms printed made-up staged and modified lists; they now show git's own output.
- **Keep JavaScript and TypeScript single-quoted strings intact**. `'https://…'`, `'src/**/*.ts'`, and `'… } …'` were read as Rust lifetimes, cutting lines at `//` in `trm read` and breaking outline ranges after a quoted `}`.
- **Show trait methods after `;` declarations in outlines**. A declaration ending in `;` (trait method, prototype, tuple or unit struct) no longer takes over the next `{ … }` block, so default trait methods stay visible in outlines and `-s`.
- **Cover multi-line Python signatures in outline ranges**. A `def` whose parameters span lines now includes its body in outlines, `-s`, and enclosing blocks.
- **Give nested JSON keys their full range**. In 2-space files like `package.json`, `"scripts": {` now spans its block instead of one line.
- **Stop crashes on non-ASCII text in transcripts and symbol search**. `trm audit` and `trm ui` no longer panic on commands like `echo \é` or `\u000é` in session logs, and `trm read -s α` no longer panics when an earlier match is rejected.
- **Show real counts in `trm inspect` breakdown tables**. The By mode, By agent, and By lang rows read the keys `trm export` writes, instead of showing `0 ev` and `0 saved (0.0%)` on every row.
- **Keep concurrent edits to `~/.claude/settings.json`**. `trm install --hook` and `trm uninstall` now stop with "changed since preflight" if the file changed after they read it, instead of overwriting the newer settings.
- **Stop sandboxed log pruning from dropping new telemetry records**. Writers of the main log now also hold its own lock, which a sandboxed process prunes under, and `trm stats --reset` takes both locks.
- **Refresh `trm ui` audit numbers after session files are rewritten**. A transcript rewritten in place with the same length, or truncated after growing during a scan, is read again instead of serving stale entries.
- **Stop MCP servers that a wrapper started**. `trm audit --context --probe-mcp` now runs each server in its own process group and stops the whole group, so servers launched through `npx`, `uvx`, or `sh -c` no longer keep running in the background.
- **Keep Codex sessions with binary tool output in turn savings**. `trm stats --recommend` and `trm export` skip a line that is not UTF-8 instead of dropping the whole session, skip transcripts of other sessions by name, and reuse one read buffer.
- **Stream unchanged `trm pipe` input and stop draining binary `--raw` reads**. `trm pipe`, `trm pipe --raw`, and `--all` copy input through as it arrives instead of holding it all in memory, and `trm read --raw` on a binary file takes its size from the file system, so `/dev/zero` no longer hangs.
- **Keep `trm rg` flag values with their flags**. A value after `-r`, `-g`, `-t`, `-A`, `--glob`, `--replace`, a cluster ending in `e` such as `-ie`, and other rg options that take one, now reaches rg even when it looks like `--max`, `--raw`, or `--all`.
- **Lighter `trm ui` session scans**. Session folders reached through a directory symlink are no longer walked (a link back up looped), a missing session's transcript is searched for at most every 30 seconds, and the audit read buffer shrinks again after a very long line.
- **Check binaries in `trm doctor` without `which`**. Tools are found by scanning `PATH`, so minimal containers without `which` no longer show `[n/a]`, and a folder at the hook script path no longer counts as an installed hook.
- **Keep trait methods after `&'static` declarations with a trailing comment**. A Rust lifetime before `// …` no longer hides the `;`, so the next default method stays in outlines and `-s`.
- **Count binary `trm pipe --summary` and `--logs` input without holding it**. Binary input is now detected before anything is buffered, so a large binary stream no longer fills memory.
- **Quit `trm ui` on Ctrl+C pressed with other keys**. Ctrl+C pressed twice, or right after a key, now exits instead of being ignored.
- **Wait for whole lines before reading models from a live session**. A transcript line still being written no longer adds a wrong provider to the session's model history.
- **List a Cursor MCP config once when run outside a git repository**. From the home folder, `~/.cursor/mcp.json` is no longer also counted as an unapproved project config.
- **Leave abbreviated `git status` format flags to git**. `trm git status --porc=v2`, `--sho`, and `--nul` now get git's own output instead of a misread summary.
- **Find a session's model after earlier mentions of the word**. A transcript line with `"model":null` or `"model"` as a value before the real field no longer leaves the session labeled `unknown`.
- **Show negative savings in `trm inspect`**. Gross savings and bucket rows for modes that add tokens, like `rg --block`, now show their cost as a negative number instead of 0.
- **Stop ranged, head, and tail reads at binary input**. `trm read -r`, `--head`, and `--tail` on a binary stream such as `/dev/zero` or a pipe now report it as binary right away instead of reading without end.
- **Read Rust raw and multi-line strings in outlines**. Braces and quotes inside `r"…"`, `r#"…"#`, `br"…"`, and strings that span lines no longer shift outline ranges, so functions with string fixtures or regexes get their full range.
- **Remember session models between `trm stats` runs**. The models found in agent transcripts are saved in `~/.cache/trm`, so `trm stats`, `trm export`, and `trm ui` read only lines added since the last run instead of every transcript again (1.9 s to 0.15 s for a week of Codex sessions).
- **Keep edits made to agent rule files during `trm install`**. `trm install`, `trm uninstall`, and `trm map` stop with "changed since preflight" if `CLAUDE.md`, `AGENTS.md`, or another rule file changed after they read it, instead of overwriting it.
- **Refuse symlinked log and cache files on Linux Arm**. The no-follow open flag used the x86 value on aarch64 and arm, where it meant something else.

## v0.3.29 — Instant TUI Startup with Loading Indicator

### Fixes

- **Launch `trm ui` immediately with a loading indicator**. Interactive startup now renders the navigation bar and an animated spinner right away while telemetry, session logs, and context snapshots load in the background instead of waiting on a blank terminal.

## v0.3.28 — Faster TUI Window Switching and Incremental Log Scans

### Fixes

- **Speed up `trm ui` window switching and live refreshes**. Cache parsed session transcripts per file and incrementally scan only newly appended bytes instead of re-reading multi-gigabyte agent logs on every `w` press or 2-second refresh. Stream session files with a reused byte buffer instead of loading whole transcripts into memory, and poll terminal input without the 200ms blocking stall so finished refreshes paint immediately.

## v0.3.27 — Plain ls Listings and Build Diagnostics

### Fixes

- **Keep plain `trm ls` listings newline-separated**. `trm ls`, `trm ls -a`, and `trm ls -1` stay one entry per line when capped at 80 entries instead of joining names onto one comma-separated line, so downstream pipes like `head`, `tail`, and `grep` work consistently.
- **Keep build diagnostics visible on progress lines**. Swift warnings, errors, notes, and failed test suite names stay visible even after build progress prefixes, and compiler diagnostics on Cargo progress lines are preserved too.

## v0.3.26 — Failure Details in Trimmed Logs

### Fixes

- **Keep failure details in long logs**. `trm pipe --logs` preserves up to 25 distinct `FAIL` blocks from the omitted middle, including adjacent `input:` and `contract:` lines. Repeated blocks share one slot, leaving room for different failures and the existing error and warning preview.

## v0.3.25 — Search Accuracy and Retry Detection

### Fixes

- **Show small results inside build directories**. When searching directly under paths like `target/debug` or `node_modules`, `trm find` preserves up to 5 paths totaling at most 100 estimated tokens. Broad searches keep their existing filters.
- **Reduce false alarms when polling a growing file**. Stats skip a possible `rg` miss when the first search showed all rows without shortening any lines and a subsequent `--all` search of the same file returned more rows and bytes.
- **Keep the only `find` match visible**. `trm find` now prints a single matching path in full, even inside directories such as `node_modules` or `target`.
- **Count Unicode characters in line limits**. `rg`, `grep`, and `read` now apply `--max-chars` by Unicode code point. Truncation notices report omitted characters instead of UTF-8 bytes.
- **Finish formatted range reads on open pipes**. Bounded reads such as `trm read - -r 3-4 -L` return once the last requested line is complete. Outlines and whole-file fingerprints still require the full input.
- **Verify search matches before expanding blocks**. `trm rg` keeps the captured results for stdin and falls back to them if a matching line has changed since ripgrep read it.
- **Keep search matches visible when context is trimmed**. `trm rg` reserves space for matching lines across files before adding nearby context from `-A`, `-B`, or `-C`. Omission notices distinguish matches from context.

## v0.3.24 — Reliable Range Reads and Retry Reporting

### Fixes

- **Save complete line ranges**. When redirecting `trm read -r` to a file, repeated reads preserve the requested bytes and leave the delta cache unchanged, even with `--delta`.
- **Stop reading once a bounded range is complete**. Plain range reads such as `trm read - -r 1-2` can finish while the pipe is still open. Reads that need a full line count or file fingerprint still scan to the end.
- **Show the actual retry mode**. `trm stats --misses` now labels an `rg --all` retry as `all` and keeps range details for file rereads.
- **Reduce false retry reports for piped searches**. `trm rg` compares all matching rows before trimming using a keyed hash. Different results no longer count as the same search. Piped `rg --raw` and `grep` retries can go uncounted when their results cannot be verified.

### Maintenance

- Golden, integration, and parity tests now isolate commands from personal TRM and ripgrep settings, including range deltas that could change repeated reads.
- Telemetry calls now use named fields for read, search, and command events. The log format is unchanged.
- Split telemetry storage into modules for event records, agent identity, fingerprints, command locations, and log maintenance.

## v0.3.23 — Fewer Ripgrep Retries and Complete Piped File Lists

### Fixes

- **Show more matches from one file or a pipe**. `trm rg` uses the total match budget (50 by default) for stdin and searches with one matching file. An explicit `--per-file` still applies, and file searches honor a nondefault `rg_per_file` setting.
- **Keep file lists intact in pipelines and redirects**. `trm rg --files`, `-l`, and `--files-without-match` pass through the complete native path list when stdout is not a terminal. Terminal listings still group and cap paths.

## v0.3.22 — Overlapping Range Reads and Antigravity Model Attribution

### Fixes

- **Show the model for Antigravity desktop sessions**. Live events and stats now look up the model in the matching desktop or CLI transcript when an event records only the agent name.

### Improvements

- **Measure savings from overlapping range reads**. `trm stats --recommend` and the UI Recommendations tab show how much output a reminder could save when the same session rereads unchanged lines within 15 minutes. After at least five overlaps and 1,500 estimated tokens of savings, the tab offers to enable `delta_ranges` under `[read]`.
- **Try range shortening on a single read** with `trm read --delta <file> -r START-END`. TRM replaces the overlap with a reminder only if that saves bytes. Use `--raw` to print the complete range.

## v0.3.21 — Shorter Agent Rules and Adoption That Counts What Can Be Trimmed

### Fixes

- **Keep exact `trm cat` reads out of large automatic passthrough reports**. The UI and exports classify these reads as raw, including in existing telemetry.

### Improvements

- **Stop asking agents to prefix commands that save nothing**. The managed rules no longer list `cat`, `head`, `tail` or `sed -n`; `trm read` is still advised for shorter reads. Rerun `trm install` to update installed rules. Plain reads no longer appear in repeated-read statistics.
- **Count exact output apart from adoption**. `cat`, `head`, `tail`, `sed -n` and unlimited `grep` print the same with or without `trm`, so `trm audit`, the dashboard and exports no longer count them as adoption or bypasses. They are shown as one "exact output" figure. Adoption percentages are not comparable with earlier versions.

### Testing

- **Benchmark targeted reads against full-file reads**. The benchmark counts the outline and all follow-up reads, checks that they retrieve the requested Swift source, and measures the savings from reusing an unchanged header. An integration test covers Swift symbol and range reads.

## v0.3.20 — A Useful Map Trial, Clearer Recommendations, and Safer Test Runs

### Fixes

- **Make turning `map` on reach the agents**. Turning it on only saved a setting, so the trial could stay at "waiting for first use". `trm map on` and the Recommend tab now add a marked note to `CLAUDE.md` and `AGENTS.md` asking agents to run `trm map` at the start of a session; turning it off removes the note. Start a new agent session afterwards: running ones have not read the note. If `map` is already on but unused, the Recommend tab offers to add the note and keeps the trial's start. Links leading outside the checkout are left unchanged.
- **Keep benchmarks and tests out of an inherited Git repository**. With `GIT_DIR` or related variables set, as a Git hook can do, the benchmark scripts and the test suite could write fixture commits, staged files or settings into that repository. Both now drop those variables.
- **Count only changed lines in the diff benchmark**. `scripts/benchmark-diffs.py` no longer counts `/dev/null` headers.

### Improvements

- **Lay out the end of `trm stats --recommend` as tables and lists**. Trim misses, range overlap and repeated operations are now tables, each tip is listed once, and turn savings and recommendations are aligned. A terminal wraps explanations and shortens long labels; piped output keeps them whole.

## v0.3.19 — Rule Costs, Clearer Adoption Counts, and Git Checks

### Improvements

- **Show what the managed rules cost**. `trm doctor` and `trm stats` show the estimated tokens of each installed rule block. A test caps the size of each generated block.
- **Add `rg` to managed agent rules when ripgrep is available**. `trm install` adds `rg` alongside `grep` when an executable `rg` is on `PATH`. When ripgrep is missing, `trm install` and `trm doctor` suggest installing it. Rerun `trm install` after adding or removing ripgrep to refresh the rules.
- **Clarify adoption and event totals**. The dashboard and `trm audit` label adoption as a count of eligible non-piped shell calls found in transcripts. The dashboard and `trm stats` label provider/model totals as recorded TRM events, including piped runs.
- **Show Claude how to read an exact line range**. The managed Claude Code rules now include `trm read <file> -r 20-40` as an example.
- **Count Git diff checks separately from adoption**. The dashboard, `trm audit`, and JSON exports report whitespace checks and status-only diffs separately. The hook leaves `git diff --check`, `git diff --quiet`, and `git diff --exit-code -s` unwrapped, and `trm git` preserves their native output and exit status. Patch-producing `git diff --exit-code` calls still count toward adoption.

## v0.3.18 — Ordered Cargo Output, Safer Hooks, and Exact Reads

### Fixes

- **Preserve Cargo output order in shared captures**. When stdout and stderr go to the same pipe or a recognized agent capture file, TRM reads both streams through one pipe. Failing test output stays visible, and merged runs that explicitly request test output pass through unfiltered.
- **Preserve shell arguments in hook rewrites**. The hooks check literal shell words, including quoted paths and joined flags. Segments with expansions or flags TRM would consume stay as written.
- **Preserve exact bytes when an automatic read returns raw output**. Small files and long files that fall back to raw keep invalid UTF-8 bytes and a missing final newline. Long files with too few symbols to outline use Minimal only when it saves bytes. Outline trials still count these reads as fallbacks.

### Improvements

- **Rewrite Cargo commands ending in `2>&1`**. The hooks support this redirect for `cargo build`, `test`, `check`, and `clippy`. Pipelines continue to run as written.
- **Rewrite eligible builds, tests, and Git commands in Claude Code Auto mode**. A chain qualifies when at least one rewritten segment is an eligible Cargo or Swift build or test, or a supported Git diff, show, or log. Claude Code still reviews the command.
- **Show matched lines for `rg` searches with 1–3 hits**. Automatic block expansion is now off by default. In a review of past sessions, agents rarely used the added code, and the blocks added more output than the follow-up reads they might have avoided. `--block` still expands matches, and `rg_auto_block = true` restores automatic expansion.

## v0.3.17 — Safer Hook Rewrites and Clearer Attribution

### Fixes

- **Show the recorded source when model attribution is missing**. The dashboard and `trm stats --by-model` show sources such as `ghostty` and `agy` when neither the provider nor the model is known.
- **Do not count heredoc lines as commands in `trm audit`**. The input of a `<<EOF` heredoc, such as the text of a script being written, appeared as bypassed commands and lowered adoption. A bypassed command that spans lines is now listed on one.

### Improvements

- **Rewrite more of what agents run**. The hooks now rewrite commands chained with `;`, and `/bin/…` or `/usr/bin/…` paths when the same program is first on `PATH`.
- **Rewrite only chains that are safe to rewrite**. A line chaining commands with `&&` or `;` is rewritten only when every command on it is a wrapped tool or a listed harmless one. Lines that set variables, source a script or define a function are now left as written; rewriting some of them made the command fail.

## v0.3.16 — More Complete Git Output and Faster Build Output Trimming

### Fixes

- **Keep every commit in `trm git show`**. A later commit's header and message were lost after a skipped file, or cut after a long one. Skipped files now keep their rename and copy lines, long commit messages are no longer cut, and word diffs (`--word-diff`, `--color-words`), `--binary` and `--output-indicator-*` run as Git. This holds under any `format.pretty`.
- **Respect `format.pretty` and other encodings in `trm git log`**. A counted log runs as Git when `format.pretty` is set to anything but `medium`, `full`, `fuller` or `raw`, and a plain log no longer replaces non-UTF-8 bytes.

### Improvements

- **Count block expansions honestly**. `trm stats` shows how many `rg` block expansions had no follow-up `trm read`, out of the total. Events without a session id, and expansions too new to have had their follow-up, are not counted, here or in the dashboard's "1-call rg".
- **Say how much changed in files `trm git diff` skips**. Skipped files now show `+N/-M`, or that a binary file changed. Generated `*.pb.go` files are skipped like lockfiles; `--all` or `--raw` shows them.
- **Shorter headers for counted `git log`**. `git log -5`, `-n 5` and `--max-count=5` now show every requested commit with its full message and notes under a one-line header (short hash, date, author), then say so. The full hash, email, time, merge line and ref names are left out; `trm git --raw log …` shows them. Any other argument runs Git as before.
- **Shorter Claude hook notes in `trm doctor`**. One line replaces two, and says what matters for your default mode.

### Performance

- **Order files faster in `trm map`**. Each file's priority is worked out once while sorting. On a generated 100,000-file Git repository on an Apple Silicon Mac, `trm map` took about 11% less time, with identical output.
- **Spend less on noisy Cargo and Swift builds**. Streamed output is read in 32 KiB chunks and each line reuses the previous line's buffer. On 50 MB of generated compiler-style output on an Apple Silicon Mac, `trm cargo build` took about 8% less time and 19% less CPU, with identical output.

### Development

- **Measure peak memory and more cases before a release**. `scripts/benchmark-latency.py` now covers startup, a 10 KiB read, `trm pipe --logs` and `trm map`, and reports peak memory for each process. The release steps compare the previous binary with the new one.

## v0.3.15 — Actionable Dashboard Recommendations and Stable Delta Reads

### Improvements

- Apply map, Delta, read-mode, and search tuning recommendations directly from the dashboard. Trials show fresh evidence before suggesting another change.
- Manage map preferences per checkout with `trm map on|off|status` and language preferences with `trm read-mode`.
- Use stable Delta content fingerprints across buffered and streamed reads. The first read after upgrading rebuilds the cached fingerprint.

### Fixes

- Preserve the Rust 1.88 minimum version for Recommend keyboard actions.
- Treat named pipes, symlinks, and oversized Delta cache entries as cache misses so a malformed slot cannot hold up raw output.

## v0.3.14 — Delta Controls, Clearer Savings, and Faster Git Status

### Improvements

- **Manage unchanged-read stubs with `trm delta`**. Use `on`, `off`, or `status` with the active config, including a `TRM_CONFIG` override. Stats and dashboard recommendations now offer commands for trying delta on one file or changing the default.
- **Show what drives estimated tool-output reduction**. Stats and the dashboard show the median reduction across calls with recorded baselines, the share of raw output from `rg --all`, and the net estimate after excluding those calls and their matched retry adjustments. Native ripgrep passthrough counts toward `rg --all` usage, with output size reported as unknown when no baseline is available.
- **Explain Claude Code hook behavior by mode in `trm doctor`**. For a configured Bash hook, doctor describes eligible rewrites in Manual, Accept edits, and Plan, and shows how to use TRM explicitly in Auto.

### Performance

- **Speed up compact Git status at repository roots**. TRM checks operation markers directly in a standard local `.git` directory and skips a second Git subprocess. It uses Git's directory lookup for other layouts and Git environment overrides.
- **Compact migrated telemetry logs**. When 32 readable fragments accumulate, TRM combines them into one private archive. Interrupted cleanup resumes on the next maintenance pass, and readers use the combined copy while cleanup is pending. This reduces the number of files that stats and audit need to open.

### Maintenance

- Add repeatable local benchmarks for read latency and Claude tool output. Report the build version in MCP probes.
- Use a stable hash and expand the unchanged-read cache to 4,096 slots to reduce collisions.
- Run release artifact downloads and publishing on Node.js 24 using pinned GitHub Actions.
- Run the Cargo output integration test on a tiny offline fixture to avoid rebuilding TRM inside the test suite. Test failures now show both output streams.
- Remove stale startup, build-time, and binary-size figures from the documentation.

## v0.3.13 — Safer Hook Updates and Stricter JSON Parsing

### Fixes

- **Reject invalid JSON numbers and strings**. The shared parser rejects leading zeros in numbers and unescaped control characters in strings. Antigravity uninstall preserves malformed hook files while still cleaning up managed rules.
- **Protect Antigravity hook settings during install and uninstall**. TRM checks for lossy JSON rewrites before editing managed rules and checks for concurrent edits before replacing or deleting the hook file. Uninstall still cleans up managed rules when it skips malformed or unrelated hook settings. If TRM detects a concurrent edit at the final check, it preserves the hook file and reports the conflict. Rule edits may already have completed.

### Maintenance

- Split file and search argument parsing, context discovery and reporting, dashboard rendering, stats recommendations and reporting, and installer hook settings into focused modules.

## v0.3.12 — Safer Search, JSON Parsing, and Telemetry

### Fixes

- **Handle malformed JSON Unicode escapes safely**. An unpaired surrogate (`"\ud83d"`, `"\ude00"`) now reads as one U+FFFD. Before, it was dropped, and a high surrogate followed by another escape such as `A` also swallowed that character. Escapes that are not four hex digits (`\u+123`) are rejected, and four bytes that end inside a multi-byte character (`\u1ééx`) return an error. The old code panicked on that input, for example in `trm hook` input.
- **Preserve invalid UTF-8 in `trm grep` matches**. With `--max-chars`, including the hook's default limits, matches containing invalid UTF-8 are shown exactly as grep wrote them. Valid long matches can still be shortened.
- **Create private directories for `TRM_LOG_PATH`**. On Unix, TRM creates missing parent directories for a custom log with owner-only permissions (`0700` before applying the umask). Existing directories keep their permissions.

### Maintenance

- Split integration tests by command family and move transcript scanning, event matching, shell classification, and reporting into separate audit modules. A seeded reference model checks audit matching across repeated calls and resumed sessions.
- Move report command parsers into their own CLI module and refresh the README listing benchmarks with a reproducible script.

## v0.3.11 — Pipeline Audit and Native Git Passthrough

### Fixes

- **Report piped commands apart from adoption in `trm audit`**. Audit counts each recognized pipeline once by its first command and reports whether TRM ran first, ran later, or was absent. The CLI and JSON export show the breakdown, and the dashboard shows the total and the most common kinds. Adoption and the JSON `total` now cover only non-piped commands, so percentages from earlier reports use a different denominator. Complex shell syntax can be skipped. `trm inspect` preserves the original adoption wording for older exports.
- **Show agents how to run tests directly and explain auto mode in `trm doctor`**. The managed rules now say to run `trm cargo test` or `trm swift test` directly. `trm doctor` explains that the Claude hook does nothing when Claude Code defaults to auto mode, and tells current, out-of-date and damaged rule blocks apart, using the same check as `trm install` (a file with a missing or doubled marker is reported as damaged, not as installed). Run `trm install` to update the rules.
- **Preserve the terminal for Git commands that run natively**. Commands such as `trm git branch`, `trm git commit`, `trm git -C <dir> status`, and `trm git --raw diff` keep Git’s color, pager, prompts, and exit status.
- **Make box-table previews opt-in**. Bare `trm` and `trm pipe` preserve every row of a MySQL-style box table by default. Use `trm pipe --summary` for a labeled preview with an omitted-row count.

## v0.3.10 — Safer Hook Rewrites and JSON Passthrough

### Fixes

- **Pass JSON through unless a summary is requested**. `trm pipe` and bare `trm` no longer replace large JSON with a sample by default, which could hide the one failing row. Use `trm pipe --summary` for a sample; it is labelled as one and says how to get the full JSON.
- **Report a killed tool the way a shell does**. When a signal ends a wrapped tool, `trm` exits with 128 plus the signal (143 for SIGTERM, 137 for SIGKILL, 130 for SIGINT) instead of 1 or 2, in the buffered, streaming, search and read paths. A tool that exits with its own code keeps it.
- **Share the Git trimming rules between the hook and the wrapper**. The hook adds `trm` to a Git command only when the wrapper would shorten it, and only when it can read the arguments exactly as the shell passes them (plain words and whole quoted words). Only a bare `git log` is rewritten; `git log my-pr` stays native. Arguments after `--` are paths, not options. Git's own `--raw`, and a trailing no-break space, no longer change what a rewritten command means: the hook leaves such commands alone.
- **Leave commands alone in Claude Code auto mode**. The Claude hook no longer rewrites Bash commands when `permission_mode` is `auto`, where a rewrite can cause a refusal. Commands that already start with `trm` are still shortened.
- **Count each Claude tool call once in `trm audit`**. Repeated records with the same call ID count once, including copies in resumed transcripts. The audit applies the time window to the original call and can match hook telemetry from its original session. This corrects inflated command counts and some false bypasses in earlier reports.

## v0.3.9 — Native Output Parity and Streaming Reads

### Features

- **Show command locations in Live**. The last column shows the repository for Git, the project folder for Cargo, and explicit search paths TRM can identify for grep and ripgrep. Native grep passthroughs appear as `grep:pass`, with `target unavailable` when no path was recorded. Narrow Git and Cargo rows wrap the location so same-named checkouts remain distinguishable. The new location field stays in local telemetry and is excluded from exports.

### Fixes

- **Preserve `rg` output for unfamiliar searches**. Options such as `--stats`, `--json`, and `-c` use native ripgrep, as do searches with `RIPGREP_CONFIG_PATH` set. If TRM cannot parse a captured result, it prints every row from that search and warns about explicit limits or block expansion it could not apply. Explicit limits disable automatic block expansion. Filenames containing newlines no longer cause expansion from another file.
- **Keep `ls` names accurate**. TRM compacts simple single-directory listings, preserves spaces in names, and quotes names that could be misread. Options that change the listing format, such as `-li` and `-lT`, use native output. Long listings with symlinks also keep native output so links and regular files remain distinguishable.
- **Stop cutting `git log` without notice**. Only a plain `trm git log` is shortened, and it says when there are more than 20 commits. Ranges, paths, `--reverse`, `--grep` and every other argument now run as Git itself, keeping color, decorations and the pager; their use is recorded without sizes.
- **Preserve bytes in unformatted reads**. `trm read --raw` and unformatted `-r`, `--head`, and `--tail` selections preserve CRLF, invalid UTF-8, and a missing final newline. Text previews report when they display replacement characters for invalid bytes. The binary guard still applies to `trm read`. Use `trm cat` for exact output from any file.
- **Reduce memory use for large reads**. Full `trm read --raw` reads stream in chunks. Bounded `-r` selections scan the input while keeping only the requested lines. Filtered reads reuse owned lines and write output in chunks to avoid extra copies.
- **Limit JSON nesting to 128 levels**. Deeply nested input no longer overflows the stack and aborts TRM. The Claude Code and Antigravity hooks treat it like invalid JSON and leave the command unchanged.
- **Show build output as it arrives**. Cargo build, check, Clippy and test, and Swift build and test, stream diagnostics on their original output streams. After 30 seconds of silence, TRM flushes unfinished lines and waits for them to end before showing recent hidden progress. Completed test runs still report totals, and `trm swiftc` runs the native compiler directly.
- **Count paths hidden by `trm find`**. Both the grouped and plain list report how many build and Git paths they omit and point to `--all`. When grouping or filtering with a notice would save no space, TRM prints the complete native result.
- **Keep each `find` path whole**. Grouped output keeps the starting path and whitespace in filenames, and quotes names that could be mistaken for separators or omission counts. Searches with non-UTF-8 paths, explicit output and action expressions such as `-print0`, `-exec` and `-ls`, and forms TRM cannot safely group keep native output.

### Maintenance

- **Pin CI actions to commit SHAs**. CI shares the release workflow’s checkout and Rust setup pins. The minimum-version job still tests Rust 1.88.0, and the macOS and Linux matrix still tests stable with Clippy and rustfmt.

## v0.3.8 — Safer Exports and More Predictable Output

### Maintenance

- **Share command execution and separate telemetry storage**. Git, file commands, Cargo, and Swift use a common runner for output handling and usage recording. Telemetry storage and retention now live apart from statistics and reporting.

### Fixes

- **Document exact output in pipelines**. Installed agent rules tell agents to use the native command or put `--raw` immediately after the TRM subcommand when the next command needs exact data.
- **Make search limits explicit**. Put `--max` and `--max-chars` before native arguments in `trm grep`. Misplaced limits produce a usage error, and native option values and arguments after `--` stay literal. Capped grep output reports how many lines exceeded the total limit, and grouped `trm rg` output identifies per-file and total omissions.
- **Anonymize exports by default**. Reports omit command flags and operands and hash paths, retaining only common file extensions. Use `--with-text` for command text and paths with limited redaction, or `--no-redact` for unmasked details. Both options write regular output files as private (`0600`) atomic replacements on Unix.
- **Keep `trm cat` exact**. Direct calls and hook rewrites use native `cat`, preserving comments and native flags. Use `trm read` for a compact preview. Filtered reads now report short omissions, including a single removed comment line.
- **Require explicit approval for project MCP probes**. `trm audit --context --probe-mcp` starts user-configured stdio servers. Use `--approve-mcp <name>` to start a specific project server for that run. Invalid or ambiguous approvals stop before any server starts. Reports identify unmeasured servers so partial schema totals are clear.
- **Preserve records in piped input**. Ambiguous text, including CSV and TSV, passes through by default. Log trimming is opt-in and collapses only identical neighboring lines. Omission notices count the original lines left out and the diagnostics actually shown. Use `--all` or `--raw` for byte-for-byte output.
- **Use native grep in installed agent rules**. The managed block defaults to `trm grep`, gives concise range and symbol examples, and explains when to use `--all` and `--raw`.
- **Test tagged releases before publishing**. Publishing requires locked Cargo tests on macOS and Linux and successful builds for all release targets. Release builds use the lockfile, and all release workflow actions are pinned to full commit SHAs.
- **Remove guessed Git savings from reports**. Compact `git status` and `git log` still count as usage. New and historical events for those summaries receive zero savings credit. `git diff` savings still use captured native output.
- **Keep search patterns out of telemetry**. `trm rg` and `trm grep` record the search engine and use a locally keyed fingerprint to match retries. TRM scrubs patterns from older logs and prunes the oldest records when log maintenance runs and the combined size exceeds 10 MiB.
- **Preserve search results and diff content**. Grouped `trm rg` keeps paths containing colons and dashes with their match and context rows. Explicitly colored output keeps ripgrep’s native formatting. `trm find -print0` preserves the original bytes, and trimmed Git diffs retain changed lines that resemble file headers.
- **Preserve directory labels in `trm ls`**. Multi-directory and recursive listings retain native output so each entry stays under its directory heading. Single-directory listings can still be trimmed.
- **Keep important Git state in summaries**. Compact status reports in-progress operations such as merges and rebases. Diffs retain file mode changes, including for skipped lockfiles. An explicit `git log` count preserves Git’s full commit messages.
- **Live output for Cargo and Swift passthrough**. Commands such as `cargo run` and `swift run`, as well as raw invocations, run directly with native stdin, stdout, stderr, and exit status. Output is visible as the tool writes it.
- **Preserve literal content when trimming comments**. Minimal and aggressive reads keep comment-like text, blank lines, and whitespace inside multiline strings, shell heredocs, and YAML block scalars. Continued shell command lines are kept verbatim.

## v0.3.7 — Exact Saved Output and Safer Rule Updates

### Fixes

- **Wrapper flag handling**. Place TRM-only flags first to make their meaning explicit. Common trailing forms still work, and ambiguous arguments are forwarded to the native tool. In trimmed output, TRM adds a placement hint when it recognizes a native error about a forwarded wrapper flag.
- **Complete saved output**. Redirected copies, patches, and command output use the native output when saved to a regular file. Explicit selections still apply. Pipes, terminals, and recognized Claude Code captures retain trimming. Use `trm cat --raw` for byte-exact copies through a pipe.
- **Safer agent rule updates**. `trm install` and `trm uninstall` reject malformed rule markers. Before replacing or removing a managed block, they save a private copy of the original file and print its path. If the backup fails, the rule file is left unchanged.
- **Native line and byte selection**. `trm head`, `trm tail`, and `trm sed` use the platform tools to preserve output bytes, diagnostics, and exit status. This covers byte counts, start-relative line counts such as `tail -n +8`, and multi-command sed scripts. Simple slices retain telemetry and quoted home-path expansion.

## v0.3.6 — Native Grep Compatibility and Streaming Tail

### Fixes

- **Native grep compatibility**. `trm grep` uses the platform's grep for native flags, regular expressions, and recursive file selection. It preserves streaming and exact output by default, with optional caps for ordinary matches. The hook applies caps only to supported search forms, and telemetry distinguishes grep retries from ripgrep retries. `trm rg` continues to provide grouped search and block expansion.
- **File aliases**. `trm tail -f` and `-F` stream through native tail. `trm cat`, `head`, `tail`, and `sed -n` accept filenames that look like flags after `--`.

## v0.3.5 — Codex Token Usage and Map Telemetry

### Features

- **Codex token usage audit**. `trm audit --cost` reports recorded total input, cached input, uncached input, and output tokens from local Codex transcripts. Supports `--since` and `--json` and reports when usage data is missing.
- **Repository map telemetry**. Record estimated tokens from the overview emitted by `trm map` as orientation cost, separate from net trimming savings. Earlier map events count as usage with unknown cost.

## v0.3.4 — Claude Hook Setup

### Features

- **Claude Code hook setup**. `trm install --hook` registers the Bash `PreToolUse` hook in Claude Code settings and preserves existing hooks. `trm doctor` reports script installation and hook configuration separately. `trm uninstall` removes the `trm` registration and script.

### Fixes

- **Test telemetry isolation**. Integration tests keep fixture activity out of the normal telemetry log, including commands launched by the Claude hook fixture. Tests that record telemetry explicitly opt in and use the same private temporary log for recording and reporting. Dashboard and export fixtures also use temporary logs.

## v0.3.3 — Actionable Recommendations & TUI

### Features

- **Actionable recommendations**. `trm stats --recommend` presents an action, its evidence with denominators, and a concrete next step. Healthy `rg --block` results appear separately under Working well.
- **Recommendations tab**. `trm ui` adds a sixth tab, an actionable count on Overview, a selectable list with details on wide terminals, and Enter-to-open details on narrow terminals. Recommendations follow the selected time window.
- **Nested YAML drill-down**. Outlines show immediate child paths under large block mappings. Use `trm read <file> -s jobs.build` to read the corresponding source block.

### Fixes

- **Repository orientation advice**. Explain when to run `trm map` and show which local Git repositories contributed to the recommendation when their paths can be identified.
- **Outline threshold advice**. Count only matched retried reads in the candidate line range and use the configured threshold, avoiding duplicate path counts and suggestions that repeat the current setting.
- **Recommendation viewport**. Keep list scrolling independent of the details pane, reset details when the selection changes, and wrap evidence and next steps within the available width.
- **Delta read advice**. Refer to the active configuration so the advice also applies when `TRM_CONFIG` is set.
- **Human-readable file sizes**. Trimmed `trm ls -lh` output preserves sizes such as `1.4M`.

## v0.3.2 — Turn Savings & Telemetry Reliability

### Features

- **Turn savings**. `trm stats --recommend`, `trm export`, and `trm inspect` report Codex transcript match coverage, the share of positive estimated savings from the first three turns, and modeled replay impact within compaction boundaries. Recommendations rank trim misses by modeled replay impact, which stays separate from net savings.
- **Repeated line ranges**. `trm stats --recommend` flags overlapping requested line ranges within the same agent session and shows how much overlap occurred in matched early turns.

### Fixes

- **Repo orientation recommendations**. `trm stats --recommend` skips the `trm map` suggestion for sessions that already ran it before their first discovery call and whose map covers the files they explored. Earlier maps outside the report window still inform the suggestion. Map usage events carry no token savings.
- **Sandbox telemetry reporting**. Stats and export can read existing private telemetry when the sandbox prevents lock creation or permission changes on files that already have the correct mode.
- **Telemetry record writes**. Append each JSON record and its newline together to reduce interleaving from concurrent writers.

## v0.3.1 — Reliability, Security & Read Performance

### Fixes

- **OpenCode attribution**. Detect OpenCode sessions so telemetry labels its `trm` calls as OpenCode rather than the terminal emulator.
- **Quoted home paths**. `trm read`, its aliases, `map`, `export`, and `inspect` expand `~` and `~/…` in path arguments, even when quoted.
- **Rust outline import previews**. Grouped `use` statements count as one import and show their path prefix, including when the group spans multiple lines.
- **Broken pipes**. Output-only commands such as `trm read` stop early and exit successfully without printing to stderr when the reader closes the pipe. Both writes and explicit flushes handle broken pipes.
- **Install and uninstall**. `trm install` and `trm uninstall` stop printing progress when stdout closes and continue applying changes to the remaining agents. Filesystem errors still reach stderr and cause a nonzero exit.
- **Atomic config updates**. `trm install` and `trm uninstall` write replacements for agent rules and hook settings before atomically swapping them into place. A failed write leaves the original intact. Updates preserve symlinks and respect read-only configs. Claude’s hook is executable as soon as it is installed.

### Security

- **Private telemetry logs**. On macOS and Linux, `trm` uses owner-only permissions for its telemetry directories (`0700`) and logs (`0600`), tightens permissions on existing user-owned logs, and refuses to follow log symlinks. Temporary logs use a private per-user directory and move into permanent storage when an atomic rename is possible. `trm stats --reset` also clears fallback and migrated logs and reports deletion errors.

### Performance

- **Faster head and tail on large files**. `trm head` stops after the requested lines. `trm tail` scans backward on seekable files and keeps only the last requested lines when streaming from stdin, named pipes, or files that reject an end seek. Absolute tail line numbers still require scanning the preceding lines.

## v0.3.0 — Repo Map, Delta Reads, Accurate Misses & Context Audit
- **Cargo formatting checks**: summarize rustfmt diffs by file and keep diagnostics and the exit status. Use `--raw` for the full diff.
- **Repository map**: show entry points, directory counts, and selected top-level declarations for a repo or subdirectory within an adjustable output budget.
- **Experimental delta reads**: opt in to unchanged-read stubs for recent full reads in the same agent session. Stats track the stubs and raw follow-ups separately.
- **Targeted outline reads**: show heading and key lookup hints and report per-language outline drill-down rates for matched follow-ups.
- **Repeated operations**: rank recurring reads and commands by cumulative output tokens in stats recommendations, export, and inspect.
- **Context audit findings**: flag large startup rule files, repeated global and repo rule blocks, and large on-demand skill bodies.
- **Byte-aware auto outlines**: use a configurable byte threshold for structured Markdown, JSON, and YAML with few lines. Automatic reads of agent instruction files keep the full text.
- **Possible trim misses**: match explicit raw or full retries to the immediately preceding matching run. Command retries use a fingerprint of the executable name, arguments, and working directory. Older command events still contribute to savings.
- **Rollout reporting**: stats, audit, and export accept an explicit UTC date or timestamp. Audit and export share an inclusive cutoff across transcript and telemetry data, and expose the resolved cutoff in reports. Inspect continues to open older exports.
- **Test runner candidates**: export and inspect show aggregate counts for recognized runners to inform future trimming support.
- **Telemetry opt-out**: set `TRM_NO_TELEMETRY=1` to stop recording new events.

## v0.2.2 — Safer Anon Exports, Exact Passthrough & Faster `git status`
- **`trm export --anon`**: allowlists command names, known subcommands, and safe flags while omitting filenames, search terms, env values, and `--flag=value` payloads.
- **`trm export` full bypasses**: exports all bypass records without the 200-entry cap; dashboard sampling now caps after timestamp sorting so recent entries aren't dropped.
- **`trm git status -z` & passthrough**: routes `-z`, `--null`, and combined short flags (`-sz`, etc.) through exact byte-for-byte passthrough without UTF-8 lossy conversion.
- **`trm git status` single scan**: drops the second `git status` telemetry invocation and estimates baseline bytes from the porcelain output.
- **`trm pipe --raw`**: writes raw stdin bytes verbatim before binary detection and UTF-8 conversion (preserving NUL and non-UTF-8 bytes).

## v0.2.1 — Smooth TUI, Clipping Fix & Accurate Hook Audit
- **`trm audit` hook-rewrite correlation**: 1-to-1 per-segment matching of pre-hook `agy` and `claude` transcript commands against `events.jsonl` by `(session_id, cmd, query/subcmd)` and timestamp (`ev_ts >= call_ts`) so commands intercepted by `trm hook` count as adopted instead of false bypasses.
- **`trm ui` clipping fix, time shortcut & lag-free input**: leaves a 1-column right margin across all terminal widths (including `<= 60` cols) and guards `\x1b[K` so `[all]` and table right borders never clip; surfaces `w:` next to the top-right time selector (`[w] time` in footer) with a `→<win>…` pending indicator; moves 2s/`w`/`r` disk refreshes onto a background thread (preserving manual context refreshes across window switches and throttling `term_size` polling).
- **`trm stats --recommend`**: skips small files (`<= small_lines` or `< 1,500` total tokens) from the "Hot repeat raw file" hint so tiny config files like `Cargo.toml` aren't flagged.

## v0.2.0 — Context Audit, Pipe Trimming, Native Hooks & Redesigned TUI
- **`trm audit --context`** (`--probe-mcp`, `--all`): audits static **turn-0** token tax across `agy`, `codex`, `claude`, `cursor`, `copilot`, and `pi` — scanning global & repo rules, enabled skills (skipping disabled plugins, `disable-model-invocation: true`, and `skills.json` exclusions), and configured MCP servers (with opt-in `--probe-mcp` stdio JSON-RPC `tools/list` schema sizing).
- **`trm pipe`** (`cmd | trm`): automatic structured stdin trimming for piped JSON payloads, SQL/TSV tables, and deduplicated logs (keeping error/warn lines verbatim and respecting the never-expand guard).
- **Native `PreToolUse` hooks (`trm hook agy|claude`)**: zero-token command rewriter with UTF-8-safe quote parsing and fail-open handling; `trm install --hook` (with `--dry-run` preview) wires `~/.gemini/config/hooks.json` for Antigravity (`agy`) and delegates `~/.claude/hooks/trm-rewrite.sh` to `exec trm hook claude` (with `settings.json` snippet + `trm doctor` verification).
- **Redesigned `trm ui` (5-tab TUI)**: 4 KPI header cards (Net Saved + 7d sparkline, Adoption %, Health, Turn-0 Tax), active orange tab/window pills, 2-column wide `Overview`, new `[5 Context]` tab, arrow/`PgUp`/`PgDn`/`g`/`p` (pause) keys, ANSI-safe narrow-pane truncation, and newest-first large passthrough sorting.
- **`trm inspect <report.json|->` & `trm export --anon`**: compact terminal summary for exported JSON reports, optional FNV-1a deterministic path hashing (`--anon` / `--hash-paths`) preserving file extensions, and full command redaction across `bypasses`, `misses`, and `large_passthroughs`.
- **Smart trimming & accuracy upgrades**: per-language bytes-per-token factors (~3.2–4.2 B/tok), minified-file byte guard (`minified_bytes = 12288` in `auto` mode), `trm git show` diff trimming, `trm stats --recommend` per-language miss-rate & `rg --block` hints, canonical `agy` agent label (with `antigravity` alias), and atomic fallback telemetry flushing.
- **Internal & build**: split `src/outline/` into modular parsers (`mod`, `brace`, `python`, `data`), added golden-file fixture tests (`tests/fixtures/`), shared zero-dep `src/json.rs`, and switched release profile to `opt-level = "s"` (~1.1 MB binary, zero external crates).

## v0.1.0 — Initial Release
- **`trm read`** (aliases: `trm cat`, `trm head`, `trm tail`, `trm sed -n`): language-aware `auto`, `raw`, `minimal`, `outline`, `aggressive`, `-r` slices, `-s` symbol jump, `--head`/`--tail`/`-c`, multi-file reads, never-expand guard, Swift/Rust raw string & JS regex-safe lexing.
- **`trm rg`** (alias: `trm grep`): file-grouped capped search, directory-grouped `--files`, automatic enclosing-block expansion on 1–3 focused hits (`--block`/`--no-block`).
- **`trm git`**, **`trm swift` / `trm swiftc`**, **`trm cargo`**, **`trm ls`**, **`trm find`**.
- **`trm stats`** (`--by-agent`, `--by-model` with per-event session timeline backfill, `--misses`, `--recommend`), **`trm audit`** (per-line timestamp adoption across Codex, Antigravity, Claude, Copilot CLI, Pi), **`trm ui`** (zero-dep flicker-free live TUI with 7-day sparkline), **`trm doctor`**, and **`~/.config/trm/config.toml`**.
- **`trm install` / `trm uninstall`**: tailored fenced always-on rules for Codex, Antigravity, Claude Code (+ optional `--hook`), Copilot CLI, Pi, and Cursor.
