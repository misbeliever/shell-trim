# TRM command reference

[Quick start](README.md) · [Agent setup](#agent-setup) · [Commands](#commands) · [Configuration](#configuration) · [Benchmarks](#benchmarks)

## Agent setup

```bash
trm install --dry-run            # preview changes
trm install                      # upsert fenced rule block across detected agents
trm install --only cursor        # target: codex | agy | claude | copilot | pi | cursor
trm install --hook               # install/register PreToolUse hooks for Antigravity and Claude Code
trm doctor                       # verify PATH, agent rules, hooks, config & telemetry
trm uninstall                    # cleanly remove only the trm block & hooks
```

*Cursor tip: `trm install` writes `~/.cursor/rules/trm.mdc`, though some Cursor desktop IDE versions also require adding the rule under **Settings → Rules → User Rules**.*

### Managed rules

`trm install` updates the block between `<!-- trm:start -->` and `<!-- trm:end -->` in each detected agent’s rules. Rerun it after upgrading TRM or installing ripgrep. The rules direct agents to `trm read` for shorter reads and leave exact pipelines to native tools.

| Agent | Rule file |
| --- | --- |
| Codex | `~/.codex/AGENTS.md` |
| Antigravity | `~/.gemini/config/GEMINI.md` |
| Claude Code | `~/.claude/CLAUDE.md` |
| GitHub Copilot CLI | `~/.copilot/copilot-instructions.md` |
| Pi | `~/.pi/agent/AGENTS.md` |
| Cursor | `~/.cursor/rules/trm.mdc` |

`trm install`, `trm uninstall` and `trm doctor` use the folder `CODEX_HOME` names for Codex and the one `CLAUDE_CONFIG_DIR` names for Claude Code, if set. Set them the same way for each of the three. `trm uninstall` also cleans `~/.codex` and `~/.claude`, where versions up to 0.3.42 always wrote. A file that cannot be edited is reported, also by `--dry-run`, the other agents are still handled, and the exit code is 1.

### Hook behavior

`trm install --hook` registers the Antigravity hook in `~/.gemini/config/hooks.json` and the Claude Code Bash `PreToolUse` helper at `~/.claude/hooks/trm-rewrite.sh` in `~/.claude/settings.json`. Review Claude Code hooks with `/hooks`. An entry you wrote yourself that runs the helper or `trm hook claude` is kept if its matcher is `Bash`, a list with `Bash` in it, `*`, or empty; under any other matcher, or if the `trm` it names by its path is not there, it is replaced by a `Bash` entry. `trm doctor` says when a hook is set up but cannot run, as when no `trm` is on `PATH`.

**Claude Code Auto mode.** The hook rewrites eligible Cargo and Swift builds and tests, plus supported forms of `git diff`, `git show`, and `git log`. A supported chain can also rewrite other eligible segments when it contains one of these commands. Claude Code still reviews the command. In testing, rewriting one call could cause other calls in the same response to be refused and retried. Use `trm` explicitly when you want trimming on a standalone command the Auto hook leaves unchanged. `trm doctor` explains hook coverage and reports outdated managed rules.

The hooks rewrite each command of a line that `trm` shortens. What `trm` would only pass on stays as written: `cat`, `head`, `tail`, `sed` and `swiftc`; `rg` with an option `trm` does not shorten (`-c`, `--json`, `--help`, …) or that only `trm rg` has (`--max`, `--block`, …); `ls` and `find` with other options than those `trm` reads; `cargo test -- --nocapture`. A plain `ls`, which is shortened only above 80 names, is rewritten for Claude Code and not for Antigravity, which adds a notice to every rewritten command. The same goes for `cargo test` where the environment or a Cargo configuration file sets `RUST_TEST_NOCAPTURE`, which `trm` passes through. Claude Code gets the timeout and every other field of the call back unchanged. A line chaining commands with `&&` or `;`, and a command written as `/bin/…` or `/usr/bin/…` whose program is first on `PATH`, are rewritten only when every command on the line is a wrapped tool, `cd`, `echo`, `pwd`, `wc`, `true`, `false` or a common program (`mkdir`, `cp`, `mv`, `rm`, `touch`, `chmod`, `date`, `sleep`, `make`, `npm`, `npx`, `node`, `python`, `python3`, `pytest`, `go`), without `${…}`, grouping or a background job. A command is rewritten only when its arguments are literal, quoted or not: one the shell would expand (a glob such as `*.rs`, `~`, a variable, braces) or a flag `trm` would take for itself (`--raw`, `--all`, `--no-stats` before `--`) leaves it as written. Quote a pattern (`'*.rs'`) to pass it on literally; an explicit `trm` command takes globs as usual. A line with a pipe, a redirect, `||`, a substitution or a line break is left as written, apart from a last `2>&1` on `cargo build`, `test`, `check` or `clippy`, whose output `trm` keeps in the order Cargo printed it. In Claude Code, `grep` and `find` stay as written: its shell defines them as functions that run its own tools, which skip ignored files (`grep`) and take other options than the system's (`find`), so `trm grep` and `trm find` would give other results. The same goes for `rg` when none is on `PATH`. `/usr/bin/grep` and `/usr/bin/find` name the system's tools and are still rewritten, and an explicit `trm grep` or `trm find` always runs them; the Claude Code hook adds no limit to a `trm grep` Claude wrote itself. The rules for Claude Code leave `grep` and `find` out for the same reason. Both hooks leave the command unchanged if the input JSON is invalid or exceeds 128 nested arrays or objects.

### Backups and removal

`trm uninstall` removes trm's own entries and helper. Your own text in a rule file is not changed, and an empty file stays. If trm cannot tell or edit an entry that still names its hook, it says so, keeps the helper and exits with 1. A settings file is laid out anew when the hook is added or removed; its original is saved before the first such change, and a settings file trm created is deleted once nothing else is in it. Before replacing or removing a rule block, trm saves the original file beside it as `<file>.trm-backup-<time>-<n>` (readable only by you) and prints the path; if that fails, the file is left unchanged. Backups are never overwritten or deleted by trm. trm refuses to edit a file whose markers are ambiguous, such as inline, duplicated or inside a code block.

## Commands

[Reading files](#reading-files) · [Search](#searching-with-ripgrep) · [Builds](#builds-and-tests) · [Git](#git) · [Pipes](#piped-output) · [Listings](#directory-listings) · [Dashboard](#terminal-dashboard) · [Map](#repository-map) · [Stats](#savings-and-retries) · [Audit](#audits-and-reports)

**Saved and piped output is exact.** When stdout is redirected to a file (`> out`, `>> out`) or read by another command (`trm rg x | wc -l`, `n=$(trm git log)`, `diff <(trm git diff) old.diff`), `read`, `cat`, `rg`, `git`, `ls`, `find`, `cargo`, `swift` and `pipe` run the real tool, so copies, patches and counts are complete. Selections you ask for are kept (`-r`, `-s`, `--outline`, `rg --max`, …). This includes `>> out 2>&1`. For `cargo` and `swift`, which print most of their output on stderr, it also holds when only stderr is saved or read by a command (`2> log`, `2>&1 >/dev/null | grep …`). Output an agent or a terminal reads directly is still trimmed. An agent also reads through a pipe, so TRM looks at the shells above it: a shell that prints somewhere else than TRM does has given TRM's output to another command, and so has one that passed it on as a file (`<(trm …)`). If TRM cannot tell, output is exact, as it always is in `csh` and `tcsh` except on a terminal. A script or program that runs `trm` and captures its output itself looks like an agent, so add `--raw` there. Like saved output, piped output is not counted in `trm stats`. The one file whose output is trimmed is Claude Code's own command capture, recognized only by its full path: `/tmp/claude-<your user id>/<project>/<session id>/tasks/<name>.output` (`/private/tmp` on macOS), for the current session. A file you create in that exact place is trimmed too. Everything else gets exact output, including other tools that capture output in a file and Claude Code captures kept elsewhere.

### Reading files

Use `trm read` to select a range, symbol, or outline. **`trm cat`, `trm head`, `trm tail` and `trm sed` run the real tools and print exact output**; the modes below apply to `trm read` only. They take a quoted `~` as a name, as the real tools do.

```bash
# Auto mode: raw (<=80L), minimal (81-260L), outline (>260L)
trm read Sources/App/DictationController.swift

# Jump directly to a function or type body (exact raw lines, 1 call)
trm read Sources/App/DictationController.swift -s finish

# Exact raw slice before editing
trm read Sources/App/DictationController.swift -r 150-175

# Several ranges (or -s symbols) of a file at once, each under a header such as [L150-L175]
trm read Sources/App/DictationController.swift -r 1-20 -r 150-175

# Quick peeks for logs & wide JSONL (replaces head/tail/cut)
trm read logs/events.jsonl --head 5 -c 300
trm read logs/app.log --tail 30

# Multi-file reads & explicit mode overrides. A file that cannot be read, or lacks the
# -s symbol, is reported on stderr and the others are still read; the exit code is then 1
trm read src/a.rs src/b.rs
# Choose one explicit mode
trm read src/big.ts --outline
# Outline only the symbols that overlap lines 400-600, with the file's line numbers
trm read src/big.ts --outline -r 400-600
# Or use --minimal, --aggressive, or --raw (also --all)
# After --, every argument is a path
trm read --outline -- -odd-name.rs
```

**What counts as a comment.** `--minimal` and `--aggressive` keep comments that a tool acts on: Go directives such as `//go:embed`, the C code above `import "C"`, `// swift-tools-version`, `// @ts-ignore` and the like, and `# syntax=` or `# escape=` at the top of a Dockerfile. Where text and comment cannot be told apart, as with `//` beside JSX tags or a shell quote that shells read differently, the text is shown, in shell up to the end of the file. Ruby, Perl, fish and `.conf`/`.env` files keep all their comments.

**Exact bytes.** `--raw`, `-r`, `--head` and `--tail` print the selected bytes unchanged, including CRLF line endings, invalid UTF-8 and a missing final newline. Adding `-L`, `-c` or `--max-lines`, choosing a text mode, or using `auto` or `-s` produces text: if invalid bytes show up in it as `�`, a notice says so. `trm read` skips binary files (a NUL byte near the start); `trm cat` copies any file exactly.

**Large files.** Default trimming can buffer the whole file, even when it prints only a short result. For large text files, `--raw`, `-r`, `--head` and `--tail` stream the selected bytes when used without text-formatting options.

**Character limits.** `--max-chars` counts Unicode code points in `read`, `rg`, and `grep`. A single emoji can contain several code points.

**How `auto` mode stays edit-safe:**
| Condition | Effective Mode | Behavior |
|---|---|---|
| `-r`, `--head`, `--tail`, `-s` | `raw` / `symbol` | Exact unmodified lines—never breaks exact-match edits (`-s` returns the declarations that define the name, with their attributes and doc comments, e.g. Go `-s T` returns `type T` and its receiver methods; if none does, those that mention it). In shell, SQL, TOML and other files without an outline, `-s` says that it cannot look |
| `≤ 80` lines | `raw` | Zero overhead on small files |
| `≤ 80` lines & `≥ 12 KB` | `minified` | Truncates wide minified blobs safely in `auto` mode (`--raw` for full) |
| `81–260` lines | `minimal` | Leaves out lines that hold only non-doc comments, and all but the first line of a blank run, and counts them in a notice. The lines it shows are the file's own, with their trailing white space. A comment beside code stays whole (`--aggressive` strips it); **never-expand guard** falls back to `raw` if trimming wouldn't shrink output |
| `> 260` lines | `outline` | Collapses imports & bodies into declarations + `[Lstart-Lend]` ranges |

> First-class support for **Swift** (nested `/* /* */ */` comments, `///` docs, `// MARK:`, protocols, actors, extensions), **Rust**, **TypeScript/JS**, **Python**, **Go**, **C/C++/Obj-C**, **Shell**, **SQL**, **Markdown**, **JSON**, and **YAML**.

---

### Searching with ripgrep

`trm rg` wraps ripgrep and accepts its flags. It shortens only searches it understands:

| Options | Result |
|---|---|
| `-n`, `-i`, `-S`, `-s`, `-w`, `-x`, `-F`, `-e`, `-g`, `-t`, `-T`, `-u`, `-H`, `--hidden`, `--no-ignore`, `--sort` and their long forms | Grouped; `--block` expands matches |
| The same with `-v`, `-m`, `-A`, `-B` or `-C` | Grouped, never expanded |
| `-l`, `--files`, `--files-without-match` | Grouped by folder on a terminal, in `rg`'s order with `--sort` or `--sortr`. Pipes and redirects get native output. |
| Anything else, including `-c`, `-o`, `-r`, `--column`, `--json` and `--stats` | `rg` itself: its own bytes, exit status and terminal |

For `-A`, `-B`, and `-C`, matching lines take priority over context across all files. Remaining space goes to nearby context in file order. Omission notices distinguish skipped matches from context.

When only one file matches, or you pass `--max N`, `trm rg` uses the total match budget unless you pass `--per-file` or change the configured per-file limit from its default of six. So `trm rg --max 20 x` shows the first 20 matches, like `rg x | head -20`, and says how many it left out.

**With `RIPGREP_CONFIG_PATH` set, every search is `rg` itself**, because a config can change what any option prints, so there are no `rg` savings. `--max`, `--per-file` and `--max-chars` turn automatic expansion off and apply even when the cut result is longer than native output; an explicit `--block` takes precedence over them. When a run cannot honor `--block` or one of those limits, including when captured output cannot be parsed, one line on stderr says so. If any captured line is not a match or context row (a binary-file message, a name containing a newline, text that is not UTF-8), every captured line is printed. The search runs once; a second `rg` only finds the match inside long lines that are already captured. That output, and grouped searches that would not be shorter, are what `rg -n` prints. File names appear only where `rg` prints them: not when it searches one file, unless you pass `-H`. Shortened rows from standard input alone never name it. Line numbers are always there, because agents use them to open the match. `trm stats` measures against the output of your own command, so line numbers you did not ask for count as a cost. On a terminal, `rg` adds them itself and names each file once above its rows; `trm` measures against that.

`trm grep` runs the real `grep`, so flags, patterns and searched files behave exactly as in `grep`. Its output is exact unless you ask for a limit with `--max N` or `--max-chars N`, and a limit applies only when every flag is on the safe list: `-r -R -n -i -w -x -E -F -H -I -s -v`, `-A/-B/-C N`, `--include=`, `--exclude=`, `--exclude-dir=`. Any other flag (`-c`, `-l`, `-o`, `-e`, `--line-buffered`, …) runs exactly like `grep`, streaming included. The `--hook` rewrite, which in Claude Code leaves its own `grep` and any `trm grep` as written, touches only safe-list `grep` commands with no pipe or redirect, where the output goes straight to the agent, and adds both limits (`--all` to opt out). Shortened matches are printed as they arrive, so a search that times out still shows them; the omitted-line count follows when `grep` finishes. A row cut by `--max-chars` keeps its file name and line number, and at least 20 characters of the text around the first match, even where a long file name takes up the limit. For a regular expression `trm` asks `grep` where the match is (`grep -o -b`). If `grep` cannot say, or would take too long to (a pattern with `\1` in a very long line), the row stays whole. Indentation counts as characters left out. A row that is only a little too long stays whole where the cut form would not be shorter. `tail -f` is always handed to the real `tail`. `--max` and `--max-chars` go **before** `grep`'s own arguments (`trm grep --max 50 -rn foo .`): later, `grep` would read `--max` as its per-file `--max-count`, so `trm` stops with an error. They stay literal after `--` or as the value of a flag such as `-e`. `--max` limits the total lines across all files, and a notice counts the lines it dropped. Other `trm` options (`--all`, `--raw`, `--no-stats`) work before or after the pattern and paths, but directly after a `grep` flag they are passed to `grep` as that flag's value. The grouping and block expansion below apply to `trm rg` only.

- **Broad searches (> 3 hits):** grouped by file, trimmed indentation (spaces and tabs; the end of a line, and a line of nothing else, stay as they are), capped at 6/file & 50 total (180 chars/line, or a little more where a cut would not be shorter), or only at N total with `--max N`; each omission notice names the limit that applied. The rows under a `path (count)` line read `12:text`, or `12-text` for context, and a file with one row is printed as `path:12:text`. A path that would read as such a row, like `12-notes.md`, gets `./` in front.
- **Long lines** are cut around their first match, so the match stays in view, with the characters left out counted on each side: `40:[+212 chars] …text… [+95 chars]`. Lines without a match, such as context, keep their start. So can lines of several KB when `-w` is used with a pattern that repeats (`*`, `+`, `{`), because finding the match there could take very long.
- **Block expansion (`--block`):** expands up to three matches to their **enclosing function/method bodies** (or `±8` raw lines), so an agent that needs the code gets it in the same call. Blocks that share lines are printed as one. All blocks together stay within 120 lines and 12 KB; matches that are in none of them are counted at the end. When the first block alone is over 12 KB, as in minified files, or a file is not UTF-8, the matched lines are shown and stderr says why. It is off by default because agents rarely used the added code. Set `rg_auto_block = true` to expand searches with 1–3 hits automatically; where the blocks would leave a match out, it shows the matched lines.
  Stdin searches keep their captured results. For files, expansion falls back to the captured results if a line being expanded no longer matches the original text at that line number.

```bash
# Grouped & capped
trm rg "func " Sources/
trm rg "estimate_tokens" src/

# File list: grouped by directory on a terminal, exact elsewhere
trm rg --files Sources/

# Escape hatches
trm rg --all "TODO" Sources/
trm rg --block "foo" src/         # expand matches to their enclosing block
trm rg --no-block "foo" src/      # compact list even with rg_auto_block = true
```

---

### Builds and tests

Strips compile progress (`[12/54] Compiling ...`, `Compiling foo v...`) and passing test lines (`Test Case ... passed`, `✔ Test ...`, `test ... ok`), keeping all compiler errors, warnings, failing test assertions, and a crisp summary.

`cargo build`, `cargo check`, `cargo clippy`, `cargo test`, `swift build`, and `swift test` stream diagnostics as they arrive. Separate streams stay separate. After 30 seconds of silence, TRM flushes any unfinished line. It waits for both streams to finish their current lines before printing recent hidden progress. For Cargo, only lines laid out exactly as Cargo's own status count as progress, and a failing build script's output under `--- stdout` and `--- stderr` is always shown. With `-v`, the commands Cargo runs and its `Fresh` lines are shown too. When a Swift build fails and no line says `error:`, the last hidden progress lines follow. The subcommand can stand after `+toolchain` and the options every subcommand takes, as in `trm cargo +nightly --locked t`. Cargo test and XCTest totals print at completion, one for each XCTest target. When a test ends its whole program, a line after the total says so, with the hidden tests of that run (`a run of 4 tests has no "test result" line: 2 passed`). `swift test` names up to five tests that began and did not finish (`2 XCTest tests began in a run without a total; not finished: -[AppTests.Login testToken]`). Each run is matched with its result by its number of tests. A line that looks like a result is shown, and is not in the total, if no open run has as many tests or if a test started the run it belongs to; when Cargo succeeds, the total says `ok`. The result of a run is shown next to the total when not every test had a line of its own that TRM could read. So it is, with the marks of the tests, when a Cargo configuration file or `--config` sets `term.quiet`; TRM reads the marks only with `-q`, `--format=terse` or `CARGO_TERM_QUIET=true`. With `swift test --parallel`, which prints no XCTest total, TRM says how many of the tests ran. Tests ignored with a reason follow Cargo's total, one line per reason (`  10 ignored: needs network`). When no test ran because none matched the name you gave, the total adds how many were left out (`0 passed; 0 failed; 7 filtered out`). Cargo’s test harness and Swift may buffer some output before TRM receives it.

TRM ends when the tool does, for these and every other command it shortens. If a process that the tool started is still running, such as a server a test left behind, TRM does not wait for it and says so on stderr; its later output is not shown. A SIGTERM, SIGINT or SIGHUP that ends TRM is passed on to the tool, except where a terminal has already sent it to both, as with Ctrl-C.

When Cargo's stdout and stderr go to the same pipe or a recognized Claude Code capture file, TRM reads both through one pipe to preserve the order of retained lines. This also applies to an explicit `trm cargo test 2>&1` captured through a shared pipe. Test runs that request test output with `--nocapture`, `--no-capture`, `--show-output`, or `RUST_TEST_NOCAPTURE` set to a value other than `0` pass through unfiltered. So do runs with `--fail-fast` after `--`, and those where a Cargo configuration file for the folder, or a `--config` option, mentions `RUST_TEST_NOCAPTURE`.

```bash
trm swift build
trm swift test
trm swiftc main.swift
trm cargo build --release
trm cargo test
trm cargo clippy

# Escape hatch for full unmodified output
trm swift --raw test
trm cargo --raw test
```

---

### Git

Compacts verbose `git status` (grouped staged, modified, and untracked files), eligible `git diff` and `git show`, bare `git log` (the newest 20 commits in `--oneline` form, with a notice when there are more, or when a listed commit has more to its message than the subject, or a note), and `git log` with only a commit count (`-5`, `-n 5`, `--max-count=5`): every requested commit with its full message and notes under a one-line header of short hash, date and author, with `Notes:` above a note. `status` prints the paths `git status` prints in that folder, relative to it unless `status.relativePaths` is off, names an unfinished merge, rebase, `am`, cherry-pick, revert, or bisect, and marks a submodule whose commit is unchanged with `(modified content)` or `(untracked content)`. It lists up to 20 conflicts, 25 staged, 25 modified and 20 untracked entries; a longer list gives the number left out and the command that shows them all. With `-uno`, or `status.showUntrackedFiles` off, it says that untracked files are not listed, and with `status.showStash` on it gives the number of stashes. `-v`, `--show-stash` and a status with `status.submoduleSummary` on run as Git itself. Eligible `diff` and `show` capture output to remove header boilerplate, replace lockfiles, `*.min.js`, `*.min.css` and `*.pb.go` with a one-line `+N/-M` stand-in, and cap large diffs while preserving file mode lines. The combined diff of a merge, as `git diff` prints it during a conflict, is neither capped nor are its lockfiles replaced. A cut diff ends with the command that prints it in full; with several cut files it shows the command for one of them, and the others need their own name in it. Use `--all` to lift the `status` and `diff` limits or `--raw` for native output.

`diff` and `show` run as Git with `--full-index`, `--abbrev` or `--combined-all-paths`, which change only lines TRM leaves out. `show` also prints Git's own output when text around the diffs, such as a tag's message or a patch file shown by its hash, has lines that look like those of a diff.

A counted log also runs as Git when `format.pretty` is set to a format other than `medium`, `full`, `fuller` or `raw`. Other forms, including `git log` with any other argument, `git show <rev>:<path>`, and `trm git --raw diff`, run as Git itself and keep its terminal behavior and exit status. Native passthrough records usage without output sizes for tracked verbs (`diff`, `status`, `log`, and `show`).

```bash
trm git status
trm git diff
trm git log
trm git show HEAD
```

*Note: `--raw` (and `--all` on `git status` and `git diff`) are handled as `trm` flags rather than forwarded to `git`; invoke `git diff --raw` directly if you need git's raw diff format.*

**Where wrapper flags go** (`git`, `cargo`, `swift`, `ls`, `find`): `--raw`, `--all` and `--no-stats` are always safe at the start (`trm cargo --raw test`). Later in the command they are taken only where they cannot be a native option's value or an argument to a program being run; otherwise they are passed through unchanged. If the tool's own error then says that flag is not one of its options, trm adds one line to stderr saying to put it first. Other failures, unfamiliar error wording, output saved to a file and passed-through commands get no hint.

**Passthrough builds:** `--raw`, `swiftc`, and any `cargo` or `swift` command `trm` does not trim (such as `run`), is the real tool: live output, its own input, streams and exit status. Statistics record the run without sizes.

---

### Piped output

Activates when piping into bare `trm` (`cmd | trm`) or via `trm pipe`. By default, text input passes through unchanged, including JSON, tables, CSV, and logs. A table preview can omit the only failing row, so previews require `--summary`. That flag samples large JSON documents (the first items and keys) and previews a single MySQL-style box table (13 intact rows plus a count of the rest). Both are labeled as incomplete and explain how to get the full output.

With `--logs` (or `-n N`, which caps lines), identical neighbouring log lines merge, and long input is cut in the middle with a notice. Lines with differing digits or timestamps are never merged. The middle preview keeps up to 25 distinct error or warning lines and up to 25 distinct failure blocks. Each block starts with the word `FAIL` and includes up to two immediately following lines labeled `input:` or `contract:` (case-insensitive). Identical blocks appear once in the preview. Different inputs or contracts count as separate failures. TRM skips detected binary input by default. Lines are compared and printed byte for byte, so two that differ only in bytes that are not UTF-8 stay apart. Use `--raw` or `--all` to return the full input, including binary data.

```bash
curl -s https://api.example.com/events | trm
docker logs api --tail 500 | trm pipe --logs
```

---

### Directory listings

`trm ls` shortens one directory at a time: with `-l`, `-a`, `-h` and their clusters it drops permission, owner and timestamp columns and the sizes of folders, and groups `dirs` and `files`, each file with its size as `ls` prints it, such as `a.json (900)` (names that could be misread there are shown quoted and escaped); with no flag, `-a` or `-1` it keeps one name per line and caps long listings at 80 entries. Every other form, including `-li`, `-lt`, `-lT`, file arguments and several paths, is `ls` itself and is recorded without sizes. A listing TRM cannot read with certainty, or a long listing that contains a symlink, stays native. So does, on a terminal, one with a name that holds control characters, which `ls` prints as `?`. `trm find` prints a single match unchanged. It also prints up to 5 paths unchanged when every starting path explicitly targets a normally hidden directory or its contents, no starting path contains a `..` component, and the output costs at most 100 estimated tokens. Otherwise it groups paths by directory and hides `.git`, `.build`, `target`, `node_modules`, and `DerivedData` and other build folders. Only folders below the starting path count: `trm find /ci/dist/app` shows the project's own files, and `trm find node_modules/pkg` also shows its `dist` and nested `node_modules`. A folder that a test names is shown too: `-name node_modules` lists those folders, and `-path '*/target/*'`, `-path '*target*.rlib'` or `-regex '.*/target/.*'` what is in them. The test has to write out at least 3 characters of the folder's name: `*` or `d*` names nothing. A negated test (`! -path …`) or one that prunes the folder from another search (`-name target -prune -o -name '*.rs'`) does not count; if every `-o` branch prunes, all the named folders are shown. A long list is cut at 80 paths, and paths outside build folders are kept first. A notice counts the hidden paths; if the shortened list plus notice would not be smaller than native output, native output is shown. `--all` shows every path; `--raw` gives exact `find` output. Only searches that name a starting path and use common tests (`-name`, `-type`, `-maxdepth`, `-o`, `-prune`, …) are shortened; TRM runs them with `-print0` so a newline in a name stays part of that name. Names containing a newline, `"`, `\`, `, ` or ` (+`, or starting with `(+`, are shown quoted and escaped. If any name is not valid UTF-8, the whole result prints as native output. Anything else, including `-print`, `-exec` and `-ls`, prints as native `find` output.

```bash
trm ls -la
trm find . -name "*.swift"
```

---

### Terminal dashboard

Run `trm ui` or `trm top` for a dashboard that refreshes every two seconds. Without a terminal it prints one frame and exits. It needs a screen of at least 20x6, and shows its figures without cards where they would not fit and with `NO_COLOR`.

- **KPI Header Cards**: Net saved + net savings of the last seven days, whatever the window, Adoption %, Health (misses/waste/1-call `rg`), and Turn-0 Tax
- **`[1] Overview`**: 2-column wide layout with Command breakdown & Agent/Model adoption
- **`[2] Agents`**: Per-agent and per-provider/model token savings
- **`[3] Misses`**: Possible trim misses, bypassed legacy commands & large passthroughs
- **`[4] Live`**: Recent TRM commands and their locations. Shows the Git checkout, Cargo project folder, and explicit grep and ripgrep search paths when available. Git and Cargo paths wrap on narrow terminals. Press `p` to pause or resume.
- **`[5] Context`**: Turn-0 tax by agent, enabled skills by source & configured MCP servers
- **`[6] Recommend`**: Select actionable recommendations and inspect their evidence and next steps
- Keys: `1–6` / `←→` / `Tab` switch views · `w` cycle window (`1h`/`24h`/`7d`/`30d`/`all`) · `↑↓` / `j`/`k` / `PgUp`/`PgDn` navigate or scroll; past the last recommendation they scroll to the rest of the tab · `Enter` opens recommendation details on narrow terminals · `p` pause · `r` refresh · `q` quit

```bash
trm ui              # interactive dashboard
trm ui --once       # single snapshot frame
```

---

#### Apply recommendations

In the Recommend tab, press Enter to apply the selected change. Diagnostic cards open Misses. For an automatic read-mode recommendation, press Enter for outline or **Shift+R** for raw. On narrow terminals, open the detail first. Check **Collecting data** to see how much fresh evidence has arrived.

Use `trm map on|off|status [dir]` to manage a checkout's map setting. `on` (also applied from the Recommend tab) starts a trial and adds a short marked note to the checkout's `CLAUDE.md` and `AGENTS.md`, asking agents to run `trm map` at the start of a session; `off` removes it. Only new agent sessions that read those files count, and running `trm map` yourself in a terminal does not. Use `trm read-mode auto <language> [dir]` to undo a language trial. Read-mode preferences affect automatic full reads that would otherwise use Minimal in the checkout and preserve explicit modes and ranges.

Recommendations that edit the active config use calls recorded with that config and its relevant settings. If the config or checkout target or the applicable setting changes while a card is open, applying it refreshes the report without writing. Global trials compare calls recorded with the same config and the relevant before or after settings. Trials stop reporting while the active setting differs from the one applied. Map cost comparisons use measured output from reads and verified single-file searches in the same checkout. They leave out sessions with discovery output of unknown size or scope.

### Repository map

```bash
trm map
trm map src --budget 400
```

The map shows entry points, directory counts, and selected top-level declarations with line references. It uses tracked files when Git is available and a filtered directory walk otherwise. It favors source directories and public declarations, caps declarations per file, and shows tests and fixtures as counts unless you map those directories directly. The default budget is 600 estimated output tokens. Roughly one quarter is available for repo shape, with the rest used for symbols and omission counts. Use `--budget N` for a different budget (minimum 32).

### Savings and retries

`trm gain` is an alias for `trm stats`.
`trm stats` estimates net token savings and flags **possible trim misses** when an agent requests raw or full output after a matching trimmed run within 180 seconds by default. For single-file `rg` searches, a later `--all` result with more rows and bytes counts as a recheck if telemetry confirms the first grouped output omitted no rows and shortened no lines. Each retry is compared with the immediately preceding matching run for that agent and session. Command matches use the original arguments and working directory. Older command events without a fingerprint still contribute to savings. A narrow reread after an outline counts as a drill-down. A raw retry can also be a deliberate verification run.

`trm stats` also reports how many `rg` block expansions no `trm read` followed within that window, out of those with a known session that are older than the window. Native reads and edits are not recorded, so this is not a count of saved turns.

```bash
trm stats -s 7d -a -m -l --misses --recommend
```

- `-s, --since <window>` — duration, `YYYY-MM-DD` at midnight UTC, `YYYY-MM-DDTHH:MM:SSZ`, or `all` (default)
- `-a, --by-agent` / `-m, --by-model` / `-l, --by-lang` — compare savings and miss rates across agents, models, and languages
- `-j, --json` — output stats as JSON; the options above and below add `by_agent`, `by_model`, `by_lang`, `misses`, `recommendations`, `working_well`, `collecting` and `trial_results`
- `--misses` — list possible misses from raw or full follow-ups
- `--recommend` — rank repeated operations by cumulative output tokens and suggest tuning or narrower commands
- `--reset` — delete the recorded telemetry, the history and the saved model names
- **Sandbox-safe logging:** writes to `~/.local/share/trm/events.jsonl` when writable, spills to `/tmp/trm-telemetry-<uid>/events.jsonl` inside sandboxed agent shells (with `TRM_HOME` set, to `.local/share/trm-fallback/` in that home), and auto-merges into the persistent log when you run `trm stats`. Records older than today's log are kept by day in `~/.local/share/trm/history/`
- **Another location:** `TRM_TELEMETRY_DIR=<dir>` keeps both logs under one folder, `<dir>/primary/events.jsonl` and, when that cannot be written, `<dir>/fallback/events.jsonl`. `TRM_LOG_PATH=<file>` names a single log with no fallback and takes precedence

---

### Audits and reports

Scans your local **Codex**, **Antigravity**, **Claude Code**, **Copilot CLI**, and **Pi** session transcripts (read-only) to measure how often agents actually use `trm` vs. falling back to raw `rg`, `ls`, `find`, `git`, or build commands — and audits static **turn-0** token bloat across rules, skill metadata, and MCP servers.

```bash
# Adoption % by agent and model over the last 24h
trm audit -s 24h -m

# Inspect the exact legacy commands agents are still running
trm audit -s 24h -b

# Report recorded Codex token usage over the last 24h
trm audit --cost -s 24h

# Audit turn-0 rule, skill & MCP config bloat (--probe-mcp starts your own stdio MCP servers)
trm audit --context
trm audit --context --probe-mcp

# Export from a known rollout date
trm export --since 2026-11-28 -o trm-anon.json

# Render a compact terminal summary from any exported JSON report
trm inspect trm-anon.json
```

`trm audit --cost` reports total input, cached input, uncached input, and output tokens from Codex transcript counters. It counts increases in each transcript, uses the snapshot timestamp for the cutoff, and supports `--json`. The totals cover retained transcript data. Forks or copies with shared recorded history may overlap, so use this report for diagnosis. Billing data is needed to determine dollar cost.

Use `-s 'Heading name'` to read a Markdown section, `-s 'key'` for an outlined JSON or YAML key, or `-r START-END` for exact lines. Markdown headings underlined with `===` or `---` count too; a `#` in indented code, front matter or a closed HTML comment does not. JSON outlines list the keys of the two outer levels that start a line, whatever the indentation. Large YAML mappings also list immediate child paths such as `jobs.build`; `-s jobs.build` returns that exact block. `trm stats --by-lang` and `trm inspect` show the outline drill-down rate for each language with observed outcomes. The rate is targeted follow-ups divided by targeted follow-ups plus possible outline misses. The comparison uses the existing retry window, so it excludes outlines without a matched follow-up.

Exported reports include a repeated-operations ranking that `trm inspect` can display. It ranks groups with at least two calls and 300 estimated output tokens, with counts for explicit raw, explicit full, and automatic passthrough requests. File reads group by path, and current command events group by invocation. Older commands group by their recorded labels and may combine different invocations.

**MCP probing runs commands.** `--probe-mcp` starts the stdio MCP servers in your own agent configuration, with your home folder as their working directory, or the folder that `claude mcp add` saved them for; they still inherit your environment, `PATH` included. Servers defined by project files (`.mcp.json`, `.cursor/mcp.json` in the repository or its parents) are **not** started: their command, arguments and environment variable names are listed. `--approve-mcp <name>` starts only that project server, for that run; add `--probe-mcp` to start your own as well. A name that matches no project server, or more than one, is an error and nothing starts. When some servers are not measured, MCP and total figures are marked partial, with how many were not started, are remote (never measured) or failed; `--json` reports the same counts.

A server starts only with exactly the command, arguments, environment and folder its entry gives. An entry with a setting that `trm` does not know or that has the wrong type is listed as `skipped` with the reason, and so is a command given as a relative path in your own configuration, unless it was saved for one folder. A file that names servers but cannot be read is one such entry, and none of its servers start. In servers that Claude Code reads, `${NAME}` and `${NAME:-default}` are filled in as it does, and a server whose variable is not set is skipped; Codex's are used as written, and those of other agents are skipped if they use variables. The servers that `claude mcp add` saved for the current folder or its repository are listed as your own. A server has three seconds to start and list all its tools; one that lists only some of them in that time counts as failed.

**Who is charged for a project file.** The turn-0 table charges each agent only for the project files it reads at startup, as its documentation says. `--agent <name>` shows the same row and lists the files behind it; `--json` names the readers of every file in `read_by`.

| Project file | Charged to |
| :-- | :-- |
| `AGENTS.md` | Codex, Pi, Antigravity, Cursor, Copilot CLI; Claude Code when there is no `CLAUDE.md`, `.claude/CLAUDE.md` or `CLAUDE.local.md` with text in the folder or above it, or when one it loads imports the file with `@AGENTS.md` |
| `AGENTS.override.md` | Codex and Pi, in place of the `AGENTS.md` beside it, also in `~/.codex` and `~/.pi/agent`; Codex passes over an empty one in `~/.codex` only |
| `CLAUDE.md` | Claude Code, Cursor, Copilot CLI; Pi when the same folder has no `AGENTS.md` |
| `.claude/CLAUDE.md` | Claude Code, Copilot CLI |
| `CLAUDE.local.md` | Claude Code |
| `GEMINI.md` | Antigravity, Copilot CLI |
| `.cursor/rules/*.mdc` | Cursor, except files with `alwaysApply: false` |
| `.agents/rules/*.md` | Antigravity, only files with `trigger: always_on` |
| `.agents/skills` | all but Claude Code |
| `.github/skills` | Copilot CLI |
| `.mcp.json` | Claude Code, Copilot CLI |
| `.cursor/mcp.json` | Cursor |

Claude Code ignores a file that is empty or holds only HTML comments. Claude Code and Pi also read their instruction files in the folders above the repository. In a git worktree inside its main checkout, such as `.claude/worktrees/<name>`, Claude Code reads only `CLAUDE.local.md` from the main checkout, and Pi leaves out the main checkout's file when the worktree has its own of that name. Any instruction file or `.agents/rules` file in this table that Claude Code imports with `@path` is charged to it too, also a rule Antigravity does not load at startup. Claude Code does not follow an import of a `.mdc`, `.mdx` or `.markdown` file, so `.cursor/rules` are never charged to it. Settings that change what an agent reads are not taken into account, and other project files, such as `.claude/skills`, `.github/copilot-instructions.md` or a file outside this table that an instruction file imports, are not scanned.

The context audit flags always-on rule files of about 1,000 estimated tokens or more and skill bodies of about 2,000 tokens or more. Skill bodies are loaded on demand and are reported separately from startup metadata. The audit also lists repeated global and repo rule blocks for the same agent. It matches text after normalizing whitespace and shows file paths and line numbers. Review the matches before consolidating instructions. Use `--all` for the full list or `--json` for structured findings.

**Reports are anonymous by default.** Paths are hashed (only common extensions such as `.rs` or `.md` are kept), and commands are reduced to known command names and subcommands; flags and operands are omitted. `--with-text` includes real paths and command text; these secrets are masked: tokens that start like those of OpenAI, GitHub, GitLab, Slack, Google, Stripe, npm or Hugging Face, `Bearer` tokens, passwords in URLs, `user:password` after `-u` or `--user`, and the value given to a name that ends in a word such as `KEY`, `TOKEN`, `SECRET`, `PASS`, `PASSWORD` or `PWD`, as in `TOKEN=…`, `--token …`, `"token": …` and `set TOKEN …`. Where it is not certain where such a value ends, the rest of the command is masked too. Secrets in another form remain, such as `mysql -phunter2`, `docker login -p …`, `{"name": "API_KEY", "value": …}` or `PASSWORD '…'` in SQL. `--no-redact` masks nothing. With either, a regular file selected with `-o` is written to a new owner-only (`0600`) file that replaces any existing one (hard links and already open handles keep the old contents); a shell redirect (`> report.json`) or explicit descriptor such as `-o /dev/stdout` uses the destination's permissions. Review either before sharing. Path hashes are not keyed, so a guessed path can be confirmed.

Audits read Codex's folder from `CODEX_HOME` and Claude Code's from `CLAUDE_CONFIG_DIR` when these are set, otherwise `~/.codex` and `~/.claude`. `--agent` takes `codex`, `claude`, `agy`, `copilot` or `pi`, and with `--context` also `cursor`, `agents` (the shared `~/.agents`) or `repo`. A call that a forked, branched or resumed session holds again counts once.

Audit and export default to the last seven days. Use `--since all` for retained history, `--since YYYY-MM-DD` for midnight UTC, or `--since YYYY-MM-DDTHH:MM:SSZ` for a specific UTC time. The cutoff is inclusive and appears in report JSON as `since_cutoff_unix_secs`. Transcript entries without their own timestamp can inherit the most recent timestamp in the session log. An explicit date or timestamp excludes commands with no usable timestamp. Duration windows and `all` keep their existing treatment of undated commands.

Adoption and bypasses come from local agent transcripts, which can predate your rollout. They count only commands whose output `trm` shortens: a bypass is one the agent ran without it, such as `git diff` or `git show HEAD`. What `trm` would print unchanged (`git status -s`, `git diff --color`, `cargo run`, `swiftc`, `rg --files`, `cargo test -- --nocapture`) is in no count without `trm`, and exact output through it, as is a run with `--raw`. `cat`, `head`, `tail`, `sed -n` and `grep` print the same through `trm` as without it, so they are counted apart as exact output, outside adoption. So is every `ls` except a long listing of one folder (`ls -l`, `ls -la`), the only form `trm ls` always shortens: a plain `ls` changes only for more than 80 names, which a transcript does not tell. Claude Code's `find` is its own tool, not the one `trm find` runs, so it is counted there too (`find_own` in `--json`). So is its `rg` when `trm audit` finds none on `PATH` (`rg_own`), as `trm rg` could not run. `trm grep` with `--max` or `--max-chars` does shorten and counts as adoption. A plain `cat` of a large code file is also counted as exact, although `trm read` could have shortened it. A command whose output goes to a file or to `/dev/null` counts as exact output too, with or without `trm`, because there is nothing to save; the native ones are `saved` in `--json`. Redirecting only errors (`2> file`) changes nothing, and neither does `cargo build > /dev/null`, whose messages the agent still reads. `Codex tool output` is the text all of Codex's tool calls returned in the window, about four bytes to a token, and how much of it Codex left out to stay under its own output limit. A command cut before its output reached the script is not seen, so the hidden part is a minimum. In `--json` it is `codex_output`; other agents are not measured. Savings and misses come from events recorded by `trm`. Compact `git status` and `git log` count as use but claim no savings, because the full output is never produced; older guessed figures for them are ignored. Token figures in savings telemetry are estimates converted from byte counts; `trm audit --cost` instead reports the token counts recorded in agent transcripts. Set `TRM_NO_TELEMETRY=1` in the environment that runs `trm` to stop recording new events. The existing logs remain available for reports. Without new events, audit may count commands rewritten by hooks as bypasses. It recognizes such a command by the event `trm` logged between the call and its end. Where the transcript does not say when a call ended, as with Antigravity, it looks 60 seconds ahead, so a longer build counts as a bypass. Events stay on disk locally and can contain file paths, `ls` and `find` arguments (including name patterns), tool and model names, and size estimates. Live location metadata stays in the local log and is excluded from exports. Grep and ripgrep search patterns stay out of the log. Reports still include timestamps, agent and model names, and configuration values. Exports also include aggregate counts for recognized test runner candidates such as pytest and Go test. These counts contain runner names and totals and leave adoption percentages unchanged.

*Smart command classification skips the lines that feed a heredoc and counts a pipeline once, by its first command (`rg foo | head -n 10` is one piped `rg`), apart from adoption. It ignores the filters after it, heredoc writes (`cat <<EOF > f`) and in-place edits (`sed -i`). It reads a subset of shell: ordinary commands, pipes, quotes, escapes, `&&`, `;`, `&`, comments and substitutions. It does not promise to match Bash on everything. A command it cannot read with confidence, for example one with a `case` statement inside `$(…)`, is left out of every count. Short flags: `-s` (`--since`), `-m` (`--by-model`), `-b` (`--bypasses`), `-j` (`--json`), `-o` (`--out`).*

## Local telemetry

**What the local log stores:** search patterns are never written. A search is labelled `rg` or `grep`, and retries are matched with a hash keyed by a random local `fingerprint.key`. For piped `rg` searches, the hash includes all matching rows before trimming. Inputs with identical matching rows can still look like retries. Piped `rg --raw` and piped `grep` retries cannot be verified because the native command writes directly to stdout, so they are excluded from retry matching. `trm audit` credits a hook-rewritten search only when that hash can be rebuilt from the transcript (Claude Code, which records the working folder); otherwise the call counts as not using `trm`. Text stored by older versions is removed on the first search or `trm stats` after upgrading; searches keep retrying until one cleanup of every log copy succeeds (marked by `<log file name>.search-text-removed` beside the log). `trm stats --reset` deletes all telemetry.

**How long it is kept:** `trm stats`, `trm ui`, `trm export` and `trm audit` move records from the main log into `history/YYYY-MM-DD.jsonl`, one file per UTC day; a command does so itself once the main log passes 4 MB. Full records stay for 90 days (`history_days`; `0` keeps them all). Before they are deleted, the day's totals by command, agent, model, language and mode are saved in `history/YYYY-MM-DD.totals.jsonl`, which is kept for good and holds no paths or session names. Nothing is deleted for its age when the config file cannot be read, or when a line in it about history is not understood; if `history_days` is given twice, the longer time counts. One day holds at most 50 MB, so a runaway script cannot fill the disk or push out other days. Logs that cannot be moved there, as in a sandbox, are limited to 50 MB together, and a log named by `TRM_LOG_PATH` stays one file of at most 10 MB; both drop their oldest records first.

A window shows what exists: `--since 30d` with six days of history covers six days. Sums always cover the whole window. To stay fast, `trm stats` and `trm ui` take days older than 14 days from their totals, so the median and lists of single calls cover the last 14 days; `--recommend`, `--misses` and `trm export` read every full record in the window. If a window starts partway through a day that only has totals, that day is left out. Totals count retries within `reread_window_secs` as set when they were saved; `--window` reads the full records again, so it changes only days that still have them.

## Configuration

All thresholds have sensible defaults and can be overridden via `~/.config/trm/config.toml` (or `$TRM_CONFIG`):

```toml
small_lines = 80
outline_lines = 260
minified_bytes = 12288
outline_bytes = 10240
delta = false
rg_max_total = 50
rg_per_file = 6
rg_max_chars = 180
rg_auto_block = false
reread_window_secs = 180
history_days = 90
```

These names also count below a `[read]`, `[rg]` or `[stats]` header, which `trm` can add itself. `trm doctor` lists every line that has no effect.

In automatic mode, Markdown, JSON, and YAML files of at least 10 KiB (10,240 bytes) can use an outline even below the small-file line limit. The outline needs at least three headings or key entries and must be smaller than the full text. Set `outline_bytes = 0` to disable the byte rule. The earlier `markdown_outline_bytes` setting is accepted as an alias. Agent instruction files such as `AGENTS.md`, `CLAUDE.md`, and `SKILL.md` stay full in automatic mode. Explicit read modes and ranges take precedence.

---

### Experimental unchanged-read stubs

Try it on one file with `trm read --delta <file>`. Use `trm delta on` to enable it by default, `trm delta off` to disable it, and `trm delta status` to see the setting and active config path. An automatic full-file read can return a one-line stub if the same agent session received the complete, unchanged file within 15 minutes. The timer starts at the last full read. A stub does not extend it. Use `--raw` to print the file again and refresh an active cache entry. For plain line ranges, TRM compares the requested lines with every range that session read from the unchanged file in the last 15 minutes (up to 32 ranges per file). Delta replaces each overlapping run of lines with one reminder, only when it saves bytes; replaced lines keep the time they were last shown, so they expire on schedule. The reminder names the range to ask for (`use -r 41-50 to reprint`), because a request that holds nothing new is printed in full: the agent asks again because those lines never reached it (an agent can cut long output) or are gone from its context. When another command reads the output (`trm read … | grep`, `x=$(trm read …)`), nothing is left out and nothing is remembered as shown; TRM compares its output pipe with those of the shells above it, and prints everything if it cannot tell. An explicit `--raw` range is always printed in full. The separate `[read]` setting `delta_ranges = true` enables this for every plain range. TRM does not recommend it: an agent can cut long output, which TRM cannot see, so a reminder can stand for lines the agent never got. In a replay of 14 days of Codex sessions that was 12% of the lines left out. `trm delta status` says when it is on, and `trm delta off` turns it off too. With telemetry enabled, `trm stats` counts the range reads that printed lines again which the session was shown within 15 minutes, as "Repeated lines"; they are not all savings. The local cache stores fingerprints, timestamps and line bounds. Agent instructions, stdin, symbols, line-numbered reads, and capped output remain outside the experiment. So does output saved to a file or sent to `/dev/null`, which the agent never saw.

**Nothing is left out in Claude Code**, even with `--delta`: its subagents run under the session id of the agent that started them, so TRM cannot tell which of them was shown a file. In other agents, a stub can still stand for a read whose output the agent cut, which is why TRM does not recommend the setting; the stub says to use `--raw` if you do not have the file.

Stats and exported reports show stub counts, estimated tokens avoided, and raw follow-ups within the configured retry window.

## Benchmarks

### Listing benchmark

Measured stdout bytes with the version after `trm 0.3.42` on macOS using a generated checkout. Native and TRM commands run with the same arguments and capture stdout through a pipe.

| Command | Native stdout | TRM stdout | Byte reduction |
|---|---:|---:|---:|
| `trm ls -la src/` | 1,497 B | 443 B | 70.4% |
| `trm find .` | 2,998 B | 616 B | 79.5% |
| `trm rg --files` | 636 B | 636 B | 0.0% |

The measured `find` output reports 82 hidden build paths under `target/`. Both `rg --files` runs honor the fixture's `.ignore` file; `trm` groups that list only on a terminal.

Regenerate with Python 3 and ripgrep installed. Native listing metadata can vary by machine.

```sh
trm cargo build --release --locked
python3 scripts/benchmark-listings.py target/release/trm
```

### Search and test output benchmark

In five synthetic searches, `trm rg --all` returned the same matches as `trm grep` with 48–61% fewer output bytes.

Run `python3 scripts/benchmark-claude-tools.py target/release/trm` with Cargo and ripgrep installed. It compares five synthetic searches with identical match sets and runs passing and failing Cargo tests. The report counts stdout and stderr together and shows exit status alongside estimated tokens. Use paired Claude sessions to measure adoption and follow-up output.

### Diff benchmark

Run `python3 scripts/benchmark-diffs.py target/release/trm`. It compares native and TRM output for synthetic diffs with many small files and long lines. It also simulates a total line limit and a line width limit, which TRM does not have, and reports whether a changed value stays visible.

### Read latency benchmark

Build with `cargo build --release --locked` and run `python3 scripts/benchmark-latency.py target/release/trm`. The script reports median and p95 latency, input throughput, stdout size, and peak memory for startup, 10 KiB, 1 MiB and 10 MiB text reads, a 10,000-line Rust outline, 100,000 log lines through `trm pipe --logs`, and `trm map` on 5,000 generated files. Timings include process startup and pipe capture. Use the same machine and sample count when comparing builds.

The benchmark scripts disable telemetry. Set `TRM_NO_TELEMETRY=1` for ad hoc benchmarks too, so repeated test calls stay out of Live and savings reports.

### Historical token estimates

Earlier measurements on a 74-file production Swift macOS codebase and `shell-trim` itself used per-language estimates of roughly 3.2–4.2 bytes per token. These rows have yet to be rerun on the current code.

| Command | Workload | Est. Raw Tokens | Est. Output Tokens | Saved |
|---|---|---:|---:|---:|
| `trm read` | `outline` (large Swift files) | 62,621 | 5,858 | **90.6%** |
| `trm read` | `auto` (all 74 Swift files) | 114,523 | 57,467 | **49.8%** |
| `trm rg` | grouped content search | 20,823 | 2,105 | **89.9%** |
| `trm cargo test` | 89 Rust tests (all passing) | 1,730 | 10 | **99.4%** |
| `trm pipe --summary` | 120-item JSON API payload (`cmd \| trm pipe --summary`) | 2,782 | 73 | **97.4%** |
| `trm git log` | 20 commits (compact oneline) | 1,115 | 470 | **57.8%** |

The historical Cargo benchmark used an all-passing run, and the outline benchmark excludes follow-up `-r` or `-s` drill-downs.
