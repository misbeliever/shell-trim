<p align="center">
  <img src="assets/banner.jpg" alt="trm (shell-trim) — cut shell noise. keep the signal." width="100%" />
</p>

<p align="center">
  <strong><code>trm</code> (shell-trim)</strong> — fast, zero-dependency Rust CLI that trims shell output for AI coding agents and tracks net context savings.
</p>

<p align="center">
  <img src="https://img.shields.io/badge/rust-2024-F97316?style=flat-square&logo=rust&logoColor=white" alt="Rust 2024" />
  <img src="https://img.shields.io/badge/dependencies-0-10B981?style=flat-square" alt="Zero Dependencies" />
  <img src="https://img.shields.io/badge/binary-~1.45%20MB-1F2937?style=flat-square" alt="Binary Size" />
  <img src="https://img.shields.io/badge/os-macOS%20%7C%20Linux-3B82F6?style=flat-square" alt="macOS and Linux" />
  <img src="https://img.shields.io/badge/agents-Codex%20%7C%20Antigravity%20%7C%20Claude%20%7C%20Copilot%20%7C%20Pi%20%7C%20Cursor-0D1117?style=flat-square" alt="Supported Agents" />
  <img src="https://img.shields.io/badge/license-MIT-6366F1?style=flat-square" alt="MIT License" />
</p>

---

## Why `trm`?

AI coding agents burn massive context on raw `cat`, `head`, `tail`, `sed -n`, `rg`, and `grep` output—repeated file paths, comment walls, and giant files dumped verbatim just to inspect one function.

`trm` sits directly at the shell layer so it works identically across **Codex**, **Antigravity**, **Claude Code**, **GitHub Copilot CLI**, **Pi**, and **Cursor**—trimming noise *before* bytes enter the context window or session transcript, while staying **edit-safe** so agents don't fail patches and re-read raw files.

**TRM can improve correctness as well as efficiency.** In a FreePaw benchmark, the default 8 KiB preview of a Swift test run omitted the failing assertion. TRM 0.3.26 reduced the same output from 14,943 bytes to 961 bytes and kept the assertion, source location, and compared values visible.

<p align="center">
<img src="assets/demo.gif" alt="trm demo — auto-block search, test trimming, and 6-tab live TUI dashboard" width="100%" />
</p>

### Listing benchmark

Measured stdout bytes with `trm 0.3.11` on macOS using a generated checkout. Native and TRM commands run with the same arguments and capture stdout through a pipe.

| Command | Native stdout | TRM stdout | Byte reduction |
|---|---:|---:|---:|
| `trm ls -la src/` | 1,497 B | 347 B | 76.8% |
| `trm find .` | 2,998 B | 616 B | 79.5% |
| `trm rg --files` | 636 B | 514 B | 19.2% |

The measured `find` output reports 82 hidden build paths under `target/`. Both `rg --files` runs honor the fixture's `.ignore` file.

Regenerate with Python 3 and ripgrep installed. Native listing metadata can vary by machine.

```sh
trm cargo build --release --locked
python3 scripts/benchmark-listings.py target/release/trm
```

### Search and test output benchmark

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

> See **[EXAMPLES.md](EXAMPLES.md)** for Before & After outputs and **[DESIGN.md](DESIGN.md)** for the empirical decisions behind `trm`.

---

## Quick Start

```bash
# 1. Install via Homebrew (macOS & Linux)
brew install misbeliever/tap/trm

# 2. Install always-on agent rules (Codex, Antigravity, Claude, Copilot, Pi, Cursor)
trm install

# 3. Verify PATH, agent rules, config, and telemetry
trm doctor
```

**Optional ripgrep.** If you often search across files, install ripgrep and rerun `trm install` to add `rg` to the managed agent rules. In the five synthetic searches in the benchmark above, `trm rg --all` returned the same matches as `trm grep` with 42–55% fewer output bytes. `trm grep` works with the system grep on macOS and Linux. The installer and doctor suggest ripgrep when `rg` is missing from `PATH`.

<details>
<summary>Or build from source (Rust, offline, zero dependencies)</summary>

```bash
git clone https://github.com/misbeliever/shell-trim.git
cd shell-trim
cargo build --release
install -m 755 target/release/trm ~/.local/bin/trm
```

</details>

`trm install` inserts a compact, fenced `<!-- trm:start --> ... <!-- trm:end -->` block into your detected agent rule files (`~/.codex/AGENTS.md`, `~/.gemini/config/GEMINI.md`, `~/.claude/CLAUDE.md`, `~/.copilot/copilot-instructions.md`, `~/.pi/agent/AGENTS.md`, `~/.cursor/rules/trm.mdc`) without touching your existing rules. The block does not ask agents to prefix `cat`, `head`, `tail` or `sed -n`, which print the same with or without `trm`; it points them to `trm read` for shorter reads. Rerun `trm install` after upgrading to refresh an older block. Pass `--hook` to also install the Antigravity (`agy`) hook in `~/.gemini/config/hooks.json` and opt in to the Claude Code Bash `PreToolUse` hook: an executable helper at `~/.claude/hooks/trm-rewrite.sh`, registered in `~/.claude/settings.json`. Review configured hooks in Claude Code with `/hooks`. The hooks rewrite each trimmable command of a line. A line chaining commands with `&&` or `;`, and a command written as `/bin/…` or `/usr/bin/…` whose program is first on `PATH`, are rewritten only when every command on the line is a wrapped tool, `cd`, `echo`, `pwd`, `wc`, `true`, `false` or a common program (`mkdir`, `cp`, `mv`, `rm`, `touch`, `chmod`, `date`, `sleep`, `make`, `npm`, `npx`, `node`, `python`, `python3`, `pytest`, `go`), without `${…}`, grouping or a background job. A command is rewritten only when its arguments are literal, quoted or not: one the shell would expand (a glob such as `*.rs`, `~`, a variable, braces) or a flag `trm` would take for itself (`--raw`, `--all`, `--no-stats` before `--`) leaves it as written. Quote a pattern (`'*.rs'`) to pass it on literally; an explicit `trm` command takes globs as usual. A line with a pipe, a redirect, `||`, a substitution or a line break is left as written, apart from a last `2>&1` on `cargo build`, `test`, `check` or `clippy`, whose output `trm` keeps in the order Cargo printed it. Both hooks leave the command unchanged if the input JSON is invalid or exceeds 128 nested arrays or objects. `trm uninstall` removes trm's own entries and helper. Before replacing or removing a rule block, trm saves the original file beside it as `<file>.trm-backup-<time>-<n>` (readable only by you) and prints the path; if that fails, the file is left unchanged. Backups are never overwritten or deleted by trm. trm refuses to edit a file whose markers are ambiguous, such as inline, duplicated or inside a code block.

---

## Commands

**Saved output is exact.** When stdout is redirected to a file (`> out`, `>> out`), `read`, `cat`, `rg`, `git`, `ls`, `find`, `cargo`, `swift` and `pipe` run the real tool, so copies and patches are complete. Selections you ask for are kept (`-r`, `-s`, `--outline`, `rg --max`, …). This includes `>> out 2>&1`. Pipes and terminals are still trimmed (except `cat`, `head`, `tail`, `sed` and `grep`, which are exact by default), so when a pipeline needs exact data, use the native command or put `--raw` immediately after the TRM subcommand, as in `trm git --raw diff | tee changes.patch`. The one file whose output is trimmed is Claude Code's own command capture, recognized only by its full path: `/tmp/claude-<your user id>/<project>/<session id>/tasks/<name>.output` (`/private/tmp` on macOS), for the current session. A file you create in that exact place is trimmed too. Everything else gets exact output, including other tools that capture output in a file and Claude Code captures kept elsewhere.

### `trm read` — Smart File Reading
Use it to read less of a file. **`trm cat`, `trm head`, `trm tail` and `trm sed` run the real tools and print exact output**; the modes below apply to `trm read` only. The optional hook rewrites bare `cat` to exact `trm cat`.

```bash
# Auto mode: raw (<=80L), minimal (81-260L), outline (>260L)
trm read Sources/App/DictationController.swift

# Jump directly to a function or type body (exact raw lines, 1 call)
trm read Sources/App/DictationController.swift -s finish

# Exact raw slice before editing
trm read Sources/App/DictationController.swift -r 150-175

# Quick peeks for logs & wide JSONL (replaces head/tail/cut)
trm read logs/events.jsonl --head 5 -c 300
trm read logs/app.log --tail 30

# Multi-file reads & explicit mode overrides
trm read src/a.rs src/b.rs
# Choose one explicit mode
trm read src/big.ts --outline
# Or use --minimal, --aggressive, or --raw
```

**Exact bytes.** `--raw`, `-r`, `--head` and `--tail` print the selected bytes unchanged, including CRLF line endings, invalid UTF-8 and a missing final newline. Adding `-L`, `-c` or `--max-lines`, choosing a text mode, or using `auto` or `-s` produces text: if invalid bytes show up in it as `�`, a notice says so. `trm read` skips binary files (a NUL byte near the start); `trm cat` copies any file exactly.

**Large files.** Default trimming can buffer the whole file, even when it prints only a short result. For large text files, `--raw`, `-r`, `--head` and `--tail` stream the selected bytes when used without text-formatting options.

**Character limits.** `--max-chars` counts Unicode code points in `read`, `rg`, and `grep`. A single emoji can contain several code points.

**How `auto` mode stays edit-safe:**
| Condition | Effective Mode | Behavior |
|---|---|---|
| `-r`, `--head`, `--tail`, `-s` | `raw` / `symbol` | Exact unmodified lines—never breaks exact-match edits (`-s` matches declarations containing the symbol name, e.g. Go `-s T` returns `type T` and its receiver methods) |
| `≤ 80` lines | `raw` | Zero overhead on small files |
| `≤ 80` lines & `≥ 12 KB` | `minified` | Truncates wide minified blobs safely in `auto` mode (`--raw` for full) |
| `81–260` lines | `minimal` | Strips non-doc comments & blank runs; **never-expand guard** falls back to `raw` if trimming wouldn't shrink output |
| `> 260` lines | `outline` | Collapses imports & bodies into declarations + `[Lstart-Lend]` ranges |

> First-class support for **Swift** (nested `/* /* */ */` comments, `///` docs, `// MARK:`, protocols, actors, extensions), **Rust**, **TypeScript/JS**, **Python**, **Go**, **C/C++/Obj-C**, **Shell**, **SQL**, **Markdown**, **JSON**, and **YAML**.

---

### `trm rg` — Grouped Search + Block Expansion
`trm rg` wraps ripgrep and accepts its flags. It shortens only searches it understands:

| Options | Result |
|---|---|
| `-n`, `-i`, `-S`, `-s`, `-w`, `-x`, `-F`, `-e`, `-g`, `-t`, `-T`, `-u`, `-H`, `--hidden`, `--no-ignore`, `--sort` and their long forms | Grouped; `--block` expands matches |
| The same with `-v`, `-m`, `-A`, `-B` or `-C` | Grouped, never expanded |
| `-l`, `--files`, `--files-without-match` | Grouped on a terminal. Pipes and redirects get native output. |
| Anything else, including `-c`, `-o`, `-r`, `--column`, `--json` and `--stats` | `rg` itself: its own bytes, exit status and terminal |

For `-A`, `-B`, and `-C`, matching lines take priority over context across all files. Remaining space goes to nearby context in file order. Omission notices distinguish skipped matches from context.

When only one file matches, `trm rg` uses the total match budget unless you pass `--per-file` or change the configured per-file limit from its default of six.

**With `RIPGREP_CONFIG_PATH` set, every search is `rg` itself**, because a config can change what any option prints, so there are no `rg` savings. `--max`, `--per-file` and `--max-chars` turn automatic expansion off and apply even when the cut result is longer than native output; an explicit `--block` takes precedence over them. When a run cannot honor `--block` or one of those limits, including when captured output cannot be parsed, one line on stderr says so. If any captured line is not a match or context row (a binary-file message, a name containing a newline, text that is not UTF-8), every captured line is printed. The search runs once. That output, and grouped searches that would not be shorter, still carry the file names and line numbers TRM asked for.

`trm grep` runs the real `grep`, so flags, patterns and searched files behave exactly as in `grep`. Its output is exact unless you ask for a limit with `--max N` or `--max-chars N`, and a limit applies only when every flag is on the safe list: `-r -R -n -i -w -x -E -F -H -I -s -v`, `-A/-B/-C N`, `--include=`, `--exclude=`, `--exclude-dir=`. Any other flag (`-c`, `-l`, `-o`, `-e`, `--line-buffered`, …) runs exactly like `grep`, streaming included. The `--hook` rewrite touches only safe-list `grep` commands with no pipe or redirect, where the output goes straight to the agent, and adds both limits (`--all` to opt out). Shortened matches are printed as they arrive, so a search that times out still shows them; the omitted-line count follows when `grep` finishes. `tail -f` is always handed to the real `tail`. `--max` and `--max-chars` go **before** `grep`'s own arguments (`trm grep --max 50 -rn foo .`): later, `grep` would read `--max` as its per-file `--max-count`, so `trm` stops with an error. They stay literal after `--` or as the value of a flag such as `-e`. `--max` limits the total lines across all files, and a notice counts the lines it dropped. Other `trm` options (`--all`, `--raw`, `--no-stats`) work before or after the pattern and paths, but directly after a `grep` flag they are passed to `grep` as that flag's value. The grouping and block expansion below apply to `trm rg` only.

- **Broad searches (> 3 hits):** grouped by file, trimmed indentation, capped at 6/file & 50 total (180 chars/line); each omission notice names the limit that applied.
- **Block expansion (`--block`):** expands up to three matches to their **enclosing function/method bodies** (or `±8` raw lines), so an agent that needs the code gets it in the same call. It is off by default because agents rarely used the added code. Set `rg_auto_block = true` to expand searches with 1–3 hits automatically.
  Stdin searches keep their captured results. For files, expansion falls back to the captured results if a line being expanded no longer matches the original text at that line number.

```bash
# Grouped & capped
trm rg "func " Sources/
trm rg "estimate_tokens" src/

# Directory-grouped file listing
trm rg --files Sources/

# Escape hatches
trm rg --all "TODO" Sources/
trm rg --block "foo" src/         # expand matches to their enclosing block
trm rg --no-block "foo" src/      # compact list even with rg_auto_block = true
```

---

### `trm swift` / `trm swiftc` & `trm cargo` — Build & Test Trimming
Strips compile progress (`[12/54] Compiling ...`, `Compiling foo v...`) and passing test lines (`Test Case ... passed`, `✔ Test ...`, `test ... ok`), keeping all compiler errors, warnings, failing test assertions, and a crisp summary.

`cargo build`, `cargo check`, `cargo clippy`, `cargo test`, `swift build`, and `swift test` stream diagnostics as they arrive. Separate streams stay separate. After 30 seconds of silence, TRM flushes any unfinished line. It waits for both streams to finish their current lines before printing recent hidden progress. Cargo test and XCTest totals print at completion. Cargo’s test harness and Swift may buffer some output before TRM receives it.

When Cargo's stdout and stderr go to the same pipe or a recognized Claude Code capture file, TRM reads both through one pipe to preserve the order of retained lines. This also applies to an explicit `trm cargo test 2>&1` captured through a shared pipe. In a shared capture, test runs that request test output with `--nocapture`, `--no-capture`, `--show-output`, or `RUST_TEST_NOCAPTURE` set to a value other than `0` pass through unfiltered.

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

### `trm git` — Compact Git Output
Compacts verbose `git status` (grouped staged, modified, and untracked files), eligible `git diff` and `git show`, bare `git log` (the newest 20 commits in `--oneline` form, with a notice when there are more), and `git log` with only a commit count (`-5`, `-n 5`, `--max-count=5`): every requested commit with its full message and notes under a one-line header of short hash, date and author. `status` names an unfinished merge, rebase, `am`, cherry-pick, revert, or bisect. Eligible `diff` and `show` capture output to remove header boilerplate, replace lockfiles, `*.min.js`, `*.min.css` and `*.pb.go` with a one-line `+N/-M` stand-in, and cap large diffs while preserving file mode lines. Use `--all` to lift diff limits or `--raw` for native output.

A counted log also runs as Git when `format.pretty` is set to a format other than `medium`, `full`, `fuller` or `raw`. Other forms, including `git log` with any other argument, `git show <rev>:<path>`, and `trm git --raw diff`, run as Git itself and keep its terminal behavior and exit status. Native passthrough records usage without output sizes for tracked verbs (`diff`, `status`, `log`, and `show`).

```bash
trm git status
trm git diff
trm git log
trm git show HEAD
```

*Note: `--raw` (and `--all` on `git diff`) are handled as `trm` flags rather than forwarded to `git`; invoke `git diff --raw` directly if you need git's raw diff format.*

**Where wrapper flags go** (`git`, `cargo`, `swift`, `ls`, `find`): `--raw`, `--all` and `--no-stats` are always safe at the start (`trm cargo --raw test`). Later in the command they are taken only where they cannot be a native option's value or an argument to a program being run; otherwise they are passed through unchanged. If the tool's own error then says that flag is not one of its options, trm adds one line to stderr saying to put it first. Other failures, unfamiliar error wording, output saved to a file and passed-through commands get no hint.

**Passthrough builds:** `--raw`, `swiftc`, and any `cargo` or `swift` command `trm` does not trim (such as `run`), is the real tool: live output, its own input, streams and exit status. Statistics record the run without sizes.

---

### `trm pipe` (`cmd | trm`) — Structured Stdin Trimming
Activates when piping into bare `trm` (`cmd | trm`) or via `trm pipe`. By default, text input passes through unchanged, including JSON, tables, CSV, and logs. A table preview can omit the only failing row, so previews require `--summary`. That flag samples large JSON documents (the first items and keys) and previews a single MySQL-style box table (13 intact rows plus a count of the rest). Both are labeled as incomplete and explain how to get the full output.

With `--logs` (or `-n N`, which caps lines), identical neighbouring log lines merge, and long input is cut in the middle with a notice. Lines with differing digits or timestamps are never merged. The middle preview keeps up to 25 distinct error or warning lines and up to 25 distinct failure blocks. Each block starts with the word `FAIL` and includes up to two immediately following lines labeled `input:` or `contract:` (case-insensitive). Identical blocks appear once in the preview. Different inputs or contracts count as separate failures. TRM skips detected binary input by default. Use `--raw` or `--all` to return the full input, including binary data.

```bash
curl -s https://api.example.com/events | trm
docker logs api --tail 500 | trm pipe --logs
```

---

### `trm ls` & `trm find` — Compact Directory & File Listing
`trm ls` shortens one directory at a time: with `-l`, `-a`, `-h` and their clusters it drops permission, owner and timestamp columns and groups `dirs` and `files` (names that could be misread there are shown quoted and escaped); with no flag, `-a` or `-1` it keeps one name per line and caps long listings at 80 entries. Every other form, including `-li`, `-lt`, `-lT`, file arguments and several paths, is `ls` itself and is recorded without sizes. A listing TRM cannot read with certainty, or a long listing that contains a symlink, stays native. `trm find` prints a single match unchanged. It also prints up to 5 paths unchanged when every starting path explicitly targets a normally hidden directory or its contents, no starting path contains a `..` component, and the output costs at most 100 estimated tokens. Otherwise it groups paths by directory and hides `.git`, `.build`, `target`, `node_modules`, and `DerivedData` and other build folders. A notice counts the hidden paths; if the shortened list plus notice would not be smaller than native output, native output is shown. `--all` shows every path; `--raw` gives exact `find` output. Only searches that name a starting path and use common tests (`-name`, `-type`, `-maxdepth`, `-o`, `-prune`, …) are shortened; TRM runs them with `-print0` so a newline in a name stays part of that name. Names containing a newline, `"`, `\`, `, ` or ` (+`, or starting with `(+`, are shown quoted and escaped. If any name is not valid UTF-8, the whole result prints as native output. Anything else, including `-print`, `-exec` and `-ls`, prints as native `find` output.

```bash
trm ls -la
trm find . -name "*.swift"
```

---

### `trm ui` (alias: `trm top`) — Zero-Dep Interactive TUI Dashboard
Live full-screen terminal dashboard (zero external crates, auto-refreshes every 2s):
- **KPI Header Cards**: Net saved + 7d sparkline, Adoption %, Health (misses/waste/1-call `rg`), and Turn-0 Tax
- **`[1] Overview`**: 2-column wide layout with Command breakdown & Agent/Model adoption
- **`[2] Agents`**: Per-agent and per-provider/model token savings
- **`[3] Misses`**: Possible trim misses, bypassed legacy commands & large passthroughs
- **`[4] Live`**: Recent TRM commands and their locations. Shows the Git checkout, Cargo project folder, and explicit grep and ripgrep search paths when available. Git and Cargo paths wrap on narrow terminals. Press `p` to pause or resume.
- **`[5] Context`**: Turn-0 tax by agent, enabled skills by source & configured MCP servers
- **`[6] Recommend`**: Select actionable recommendations and inspect their evidence and next steps
- Keys: `1–6` / `←→` / `Tab` switch views · `w` cycle window (`1h`/`24h`/`7d`/`all`) · `↑↓` / `j`/`k` / `PgUp`/`PgDn` navigate or scroll · `Enter` opens recommendation details on narrow terminals · `p` pause · `r` refresh · `q` quit

```bash
trm ui              # interactive dashboard
trm ui --once       # single snapshot frame
```

---

#### Apply recommendations

In the Recommend tab, press Enter to apply the selected change. Diagnostic cards open Misses. For an automatic read-mode recommendation, press Enter for outline or **Shift+R** for raw. On narrow terminals, open the detail first. Check **Collecting data** to see how much fresh evidence has arrived.

Use `trm map on|off|status [dir]` to manage a checkout's map setting. `on` (also applied from the Recommend tab) starts a trial and adds a short marked note to the checkout's `CLAUDE.md` and `AGENTS.md`, asking agents to run `trm map` at the start of a session; `off` removes it. Only new agent sessions that read those files count, and running `trm map` yourself in a terminal does not. Use `trm read-mode auto <language> [dir]` to undo a language trial. Read-mode preferences affect automatic full reads that would otherwise use Minimal in the checkout and preserve explicit modes and ranges.

Recommendations that edit the active config use calls recorded with that config and its relevant settings. If the config or checkout target or the applicable setting changes while a card is open, applying it refreshes the report without writing. Global trials compare calls recorded with the same config and the relevant before or after settings. Trials stop reporting while the active setting differs from the one applied. Map cost comparisons use measured output from reads and verified single-file searches in the same checkout. They leave out sessions with discovery output of unknown size or scope.

### `trm map` — Repository orientation

```bash
trm map
trm map src --budget 400
```

The map shows entry points, directory counts, and selected top-level declarations with line references. It uses tracked files when Git is available and a filtered directory walk otherwise. It favors source directories and public declarations, caps declarations per file, and shows tests and fixtures as counts unless you map those directories directly. The default budget is 600 estimated output tokens. Roughly one quarter is available for repo shape, with the rest used for symbols and omission counts. Use `--budget N` for a different budget (minimum 32).

### `trm stats` (alias: `trm gain`) — Net Savings & Auto-Tuning
`trm stats` estimates net token savings and flags **possible trim misses** when an agent requests raw or full output after a matching trimmed run within 180 seconds by default. For single-file `rg` searches, a later `--all` result with more rows and bytes counts as a recheck if telemetry confirms the first grouped output omitted no rows and shortened no lines. Each retry is compared with the immediately preceding matching run for that agent and session. Command matches use the original arguments and working directory. Older command events without a fingerprint still contribute to savings. A narrow reread after an outline counts as a drill-down. A raw retry can also be a deliberate verification run.

`trm stats` also reports how many `rg` block expansions no `trm read` followed within that window, out of those with a known session that are older than the window. Native reads and edits are not recorded, so this is not a count of saved turns.

```bash
trm stats -s 7d -a -m -l --misses --recommend
```

- `-s, --since <window>` — duration, `YYYY-MM-DD` at midnight UTC, `YYYY-MM-DDTHH:MM:SSZ`, or `all` (default)
- `-a, --by-agent` / `-m, --by-model` / `-l, --by-lang` — compare savings and miss rates across agents, models, and languages
- `-j, --json` — output stats as JSON
- `--misses` — list possible misses from raw or full follow-ups
- `--recommend` — rank repeated operations by cumulative output tokens and suggest tuning or narrower commands
- **Sandbox-safe logging:** writes to `~/.local/share/trm/events.jsonl` when writable, spills to `/tmp/trm-telemetry-<uid>/events.jsonl` inside sandboxed agent shells, and auto-merges into the persistent log when you run `trm stats`
- **Another location:** `TRM_TELEMETRY_DIR=<dir>` keeps both logs under one folder, `<dir>/primary/events.jsonl` and, when that cannot be written, `<dir>/fallback/events.jsonl`. `TRM_LOG_PATH=<file>` names a single log with no fallback and takes precedence

---

### `trm audit`, `trm export` & `trm inspect` — Adoption, Turn-0 Context & Reports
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

Use `-s 'Heading name'` to read a Markdown section, `-s 'key'` for an outlined JSON or YAML key, or `-r START-END` for exact lines. Large YAML mappings also list immediate child paths such as `jobs.build`; `-s jobs.build` returns that exact block. `trm stats --by-lang` and `trm inspect` show the outline drill-down rate for each language with observed outcomes. The rate is targeted follow-ups divided by targeted follow-ups plus possible outline misses. The comparison uses the existing retry window, so it excludes outlines without a matched follow-up.

Exported reports include a repeated-operations ranking that `trm inspect` can display. It ranks groups with at least two calls and 300 estimated output tokens, with counts for explicit raw, explicit full, and automatic passthrough requests. File reads group by path, and current command events group by invocation. Older commands group by their recorded labels and may combine different invocations.

**MCP probing runs commands.** `--probe-mcp` starts the stdio MCP servers in your own agent configuration, with your home folder as their working directory; they still inherit your environment, `PATH` included. Servers defined by project files (`.mcp.json`, `.cursor/mcp.json` in the repository or its parents) are **not** started: their command, arguments and environment variable names are listed. `--approve-mcp <name>` starts only that project server, for that run; add `--probe-mcp` to start your own as well. A name that matches no project server, or more than one, is an error and nothing starts. When some servers are not measured, MCP and total figures are marked partial, with how many were not started, are remote (never measured) or failed; `--json` reports the same counts.

The context audit flags always-on rule files of about 1,000 estimated tokens or more and skill bodies of about 2,000 tokens or more. Skill bodies are loaded on demand and are reported separately from startup metadata. The audit also lists repeated global and repo rule blocks for the same agent. It matches text after normalizing whitespace and shows file paths and line numbers. Review the matches before consolidating instructions. Use `--all` for the full list or `--json` for structured findings.

**Reports are anonymous by default.** Paths are hashed (only common extensions such as `.rs` or `.md` are kept), and commands are reduced to known command names and subcommands; flags and operands are omitted. `--with-text` includes real paths and command text; only some secret forms (common token prefixes, `*_KEY=`/`*_TOKEN=`/`*_SECRET=`/password assignments, `Bearer`) are masked, so database addresses and other keys can remain. `--no-redact` masks nothing. With either, a regular file selected with `-o` is written to a new owner-only (`0600`) file that replaces any existing one (hard links and already open handles keep the old contents); a shell redirect (`> report.json`) or explicit descriptor such as `-o /dev/stdout` uses the destination's permissions. Review either before sharing. Path hashes are not keyed, so a guessed path can be confirmed.

Audit and export default to the last seven days. Use `--since all` for retained history, `--since YYYY-MM-DD` for midnight UTC, or `--since YYYY-MM-DDTHH:MM:SSZ` for a specific UTC time. The cutoff is inclusive and appears in report JSON as `since_cutoff_unix_secs`. Transcript entries without their own timestamp can inherit the most recent timestamp in the session log. An explicit date or timestamp excludes commands with no usable timestamp. Duration windows and `all` keep their existing treatment of undated commands.

Adoption and bypasses come from local agent transcripts, which can predate your rollout. `cat`, `head`, `tail`, `sed -n` and `grep` print the same through `trm` as without it, so they are counted apart as exact output, outside adoption; `trm grep` with `--max` or `--max-chars` does shorten and counts as adoption. A plain `cat` of a large code file is also counted as exact, although `trm read` could have shortened it. Savings and misses come from events recorded by `trm`. Compact `git status` and `git log` count as use but claim no savings, because the full output is never produced; older guessed figures for them are ignored. Token figures in savings telemetry are estimates converted from byte counts; `trm audit --cost` instead reports the token counts recorded in agent transcripts. Set `TRM_NO_TELEMETRY=1` in the environment that runs `trm` to stop recording new events. The existing logs remain available for reports. Without new events, audit may count commands rewritten by hooks as bypasses. Events stay on disk locally and can contain file paths, `ls` and `find` arguments (including name patterns), tool and model names, and size estimates. Live location metadata stays in the local log and is excluded from exports. Grep and ripgrep search patterns stay out of the log. Reports still include timestamps, agent and model names, and configuration values. Exports also include aggregate counts for recognized test runner candidates such as pytest and Go test. These counts contain runner names and totals and leave adoption percentages unchanged.

*Smart command classification skips the lines that feed a heredoc and counts a pipeline once, by its first command (`rg foo | head -n 10` is one piped `rg`), apart from adoption. It ignores the filters after it, heredoc writes (`cat <<EOF > f`) and in-place edits (`sed -i`). It reads a subset of shell: ordinary commands, pipes, quotes, escapes, `&&`, `;`, `&`, comments and substitutions. It does not promise to match Bash on everything. A command it cannot read with confidence, for example one with a `case` word inside `$(…)`, is left out of every count. Short flags: `-s` (`--since`), `-m` (`--by-model`), `-b` (`--bypasses`), `-j` (`--json`), `-o` (`--out`).*

---

### `trm install` / `trm uninstall` / `trm doctor`
**Claude Code Auto mode.** The hook rewrites eligible Cargo and Swift builds and tests, plus supported forms of `git diff`, `git show`, and `git log`. A supported chain can also rewrite other eligible segments when it contains one of these commands. Claude Code still reviews the command. In testing, rewriting one call could cause other calls in the same response to be refused and retried. Use `trm` explicitly when you want trimming on a standalone command the Auto hook leaves unchanged. `trm doctor` explains hook coverage and reports outdated managed rules.

```bash
trm install --dry-run            # preview changes
trm install                      # upsert fenced rule block across detected agents
trm install --only cursor        # target: codex | agy | claude | copilot | pi | cursor
trm install --hook               # install/register PreToolUse hooks for Antigravity and Claude Code
trm doctor                       # verify PATH, agent rules, hooks, config & telemetry
trm uninstall                    # cleanly remove only the trm block & hooks
```

*Cursor tip: `trm install` writes `~/.cursor/rules/trm.mdc`, though some Cursor desktop IDE versions also require adding the rule under **Settings → Rules → User Rules**.*

---

**What the local log stores:** search patterns are never written. A search is labelled `rg` or `grep`, and retries are matched with a hash keyed by a random local `fingerprint.key`. For piped `rg` searches, the hash includes all matching rows before trimming. Inputs with identical matching rows can still look like retries. Piped `rg --raw` and piped `grep` retries cannot be verified because the native command writes directly to stdout, so they are excluded from retry matching. `trm audit` credits a hook-rewritten search only when that hash can be rebuilt from the transcript (Claude Code, which records the working folder); otherwise the call counts as not using `trm`. Text stored by older versions is removed on the first search or `trm stats` after upgrading; searches keep retrying until one cleanup of every log copy succeeds (marked by `<log file name>.search-text-removed` beside the log). The size limit is 10 MB across all log copies, oldest records dropped first. It is applied when `trm stats`, `trm ui`, `trm export` or `trm audit` reads the logs, and when a single log file passes 10 MB while being written; between those, the copies together can exceed it. `trm stats --reset` deletes all telemetry.

---

## Configuration (`~/.config/trm/config.toml`)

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
```

In automatic mode, Markdown, JSON, and YAML files of at least 10 KiB (10,240 bytes) can use an outline even below the small-file line limit. The outline needs at least three headings or key entries and must be smaller than the full text. Set `outline_bytes = 0` to disable the byte rule. The earlier `markdown_outline_bytes` setting is accepted as an alias. Agent instruction files such as `AGENTS.md`, `CLAUDE.md`, and `SKILL.md` stay full in automatic mode. Explicit read modes and ranges take precedence.

---

### Experimental unchanged-read stubs

Try it on one file with `trm read --delta <file>`. Use `trm delta on` to enable it by default, `trm delta off` to disable it, and `trm delta status` to see the setting and active config path. An automatic full-file read can return a one-line stub if the same agent session received the complete, unchanged file within 15 minutes. The timer starts at the last full read. A stub does not extend it. Use `--raw` to print the file again and refresh an active cache entry. For plain line ranges, TRM compares the requested lines with every range that session read from the unchanged file in the last 15 minutes (up to 32 ranges per file). Delta replaces each overlapping run of lines with one reminder, only when it saves bytes; replaced lines keep the time they were last shown, so they expire on schedule. An explicit `--raw` range is always printed in full. With telemetry enabled, TRM measures potential range savings even while delta is off. Both `trm stats --recommend` and the UI Recommendations tab show this evidence and offer to enable range shortening after at least five overlaps and 1,500 estimated tokens of potential savings. The separate `[read]` setting `delta_ranges = true` enables it by default. Measurement starts with new reads. The local cache stores fingerprints, timestamps and line bounds. Agent instructions, stdin, symbols, line-numbered reads, and capped output remain outside the experiment. Stats and exported reports show stub counts, estimated tokens avoided, and raw follow-ups within the configured retry window.

## Design Principles

- **Zero external crates** — TRM builds offline with an installed Rust toolchain. Cargo needs no dependency downloads.
- **Never-expand guarantee** — if trimming doesn't save bytes, `trm` transparently falls back to raw output.
- **Edit-safe by default** — slices (`-r`), peeks (`--head`/`--tail`), and symbol jumps (`-s`) always return exact unmodified lines.
- **Measure what matters** — tracks both **net savings** (after re-read waste) and **real adoption** (via session log audits).

## Development & License

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

Preview what `trm install` would change without touching any file: `trm install --dry-run`.

Licensed under the [MIT License](LICENSE). See [CHANGELOG.md](CHANGELOG.md) for release notes.
