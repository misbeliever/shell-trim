# `trm` Design Decisions & Empirical Lessons

Why `trm` is built the way it is—based on real benchmarks and live session audits across Codex, Antigravity, Claude Code, Copilot CLI, and Pi. Future contributors (human or AI) should preserve these invariants unless new data disproves them.

---

## 1. Preserve Muscle Memory: Prefix Original Commands (`trm <cmd>`)

- **Finding:** Live `trm audit` runs on Codex showed that polite rules asking the model to translate syntax (`sed -n '880,960p' App.swift` → `trm read App.swift -r 880-960`) drifted back to raw `sed -n` and `rg -n` after 15–20 turns (~30% adoption).
- **Decision:** Keep `trm read` for power features (`-s <symbol>`, `-c 300`, `--outline`), **and** support drop-in 1-token prefixes with original arguments: `trm cat`, `trm head`, `trm tail`, `trm sed -n 'A,Bp'`, `trm rg`, `trm grep`, `trm ls`, `trm find`, `trm git`, `trm swift`, `trm swiftc`, `trm cargo`.
- **Result:** Post-install Codex adoption jumped to **100%**.
- **Revision:** `trm cat`, `head`, `tail` and `sed` still work, but the installed rules no longer ask for them: they print the tool's own bytes, so the prefix saves nothing. Agents' plain reads are then absent from the repeated-read statistics.

### Native behavior is the reference

These rules apply to all new and changed behavior. Some older wrappers do not meet them yet.

- Default workflows use native macOS and Linux tools, require no extra runtime dependencies, and keep startup and command execution fast. Recommend optional tools or modes only when comparable workloads show meaningful net token savings after accounting for retries and follow-up reads.
- For every new wrapper feature, handle a command form in TRM only when its flags, option values, operands, and output semantics are understood. Otherwise, invoke the native tool with its arguments intact. Consume wrapper-only flags only where their role is unambiguous. Apply the same rule to hook rewrites.
- Add a parity test for every new or changed wrapper behavior. Run the native tool and the TRM command with the same arguments, input, and fixture on macOS and Ubuntu. Compare stdout and stderr byte for byte and check the exact exit status. The one allowed extra is a single TRM hint on stderr after the native tool's own error rejects a TRM flag that was passed through. For intentional trimming, check that the displayed content comes from native output and that omissions are clear. Include an unsupported form to verify passthrough.
- Output saved to a file or read by another command is always exact. Trim only output known to go to a reader: a terminal, a pipe the agent itself reads, or an agent's capture file that TRM can positively identify. In doubt, print exact output.
- **Why pipes are exact:** `trm rg … | wc -l` counted the shortened lines (69 instead of 1,152). In a replay of 14 days of agent commands, 102 of 353 pipelines into a filter or counter gave a different result than the native tool, 16 of them nothing at all. Exact output costs about 1.4% more Codex tool output, nearly all of it `trm rg … | head`.

## 2. Always-On Fenced Rules (`AGENTS.md` / `GEMINI.md` / `CLAUDE.md`) Over `SKILL.md`

- **Finding:** Agent skills (`SKILL.md`) use progressive disclosure—only their 1-line description is in context until the model consciously opens them. Quick muscle-memory shell calls (`head -n 5`, `grep`) bypass skills completely.
- **Decision:** `trm install` manages a compact `MANDATORY` rule block with **four lines for Codex, Claude, and Antigravity and five for other agents**, including the heading. Codex, Claude, and Antigravity start with trimmed output and reserve `--all` and `--raw` for recovering missing output; Claude's and Antigravity's blocks also forbid piping `trm` output. Every block says that `trm read -r` prints exact lines, so `--raw` and `sed -n` are not needed: Codex read four of five ranges through them, which skips the memory of lines already shown. Claude's block does not name `grep` and `find`: Claude Code's shell has its own, whose `grep` skips ignored files, and `trm` can run only the system's. The count excludes the `<!-- trm:start -->` and `<!-- trm:end -->` markers. The block lives in each agent's global always-on rules file (`~/.codex/AGENTS.md`, `~/.gemini/config/GEMINI.md`, `~/.claude/CLAUDE.md`, `~/.copilot/copilot-instructions.md`, `~/.pi/agent/AGENTS.md`, `~/.cursor/rules/trm.mdc`).
- Recheck this section whenever the installed rule block changes. Update the documented line count and behavior where needed.
- Every agent's command list except Claude's includes `grep`. Install also includes `rg` on that same line when an executable ripgrep is on `PATH`. Rerun install to refresh the rule after adding or removing ripgrep.
- **Rule of thumb:** Keep the rule block ultra-short (every extra line costs prompt tokens on every turn across every conversation), and never wrap tiny 1-line commands like `wc` whose rule line would cost more than it saves.

## 3. Opt-In Line Numbers (`-L`) & Mandatory Never-Expand Guard

- **Finding:** Benchmarking `trm read` on 74 real Swift files showed that default per-line number padding (` 42|`) added ~10% byte overhead—causing clean files in `minimal` and `raw` mode to **expand by -10.1%** compared to raw `cat`.
- **Decision:**
  - Make `-L` / `--line-numbers` opt-in for `raw`/`minimal` (while `outline` always prints `Lstart-end|` ranges).
  - Enforce a **never-expand guard** across every trimmer (`read`, `rg`, `git`, `swift`, `cargo`, `ls`, `find`): if trimmed output is `>= raw_bytes`, emit raw output transparently. Streamed Cargo and Swift runs are the exception: lines print as they arrive, so they are only ever left out, apart from the notice after a silence. So is `trm git log`, which always ends with a notice of what it leaves out.
  - `trm cargo test` prints Cargo's own result lines and adds nothing up. Until 0.3.43 it matched every test line with a run and printed one total. That took 600 lines of code, left programs out of the total whose output it did not fully understand, and showed no result at all when it was stopped. Cargo's own lines cost 8 tokens more per run in 79 outputs of past sessions. A line `test NAME ... ok` is left out only if a result that counts it follows.
- **Result:** Real Swift codebase savings jumped from **18.6% → 49.8%** (`90.6%` on files > 200 lines) with zero negative-savings reads.

## 4. Edit-Safe by Default (Avoiding the "Re-Read Tax")

- **Finding:** Stripping comments or whitespace from code right before an exact-match edit (`edit_file` / `apply_patch`) causes patch failures and forces a full raw re-read—costing _more_ tokens than reading raw once.
- **Decision:**
  - `trm cat`, `trm head`, `trm tail` and `trm sed` are the native tools: their output is always exact. Shortening happens only when `trm read` is asked.
  - Explicit slices (`-r`, `--head`, `--tail`, `-s <symbol>`) always output **exact unmodified `raw` lines**.
  - In `trm read`, small files (`≤ 80` lines) pass through `raw` untouched. Medium files are shown whole too: until 0.3.43 their comments were left out, which made up under 0.1% of all savings in daily use, needed a reader for the strings of every language, and could hide real lines.
  - Large files (`> 260` lines, configurable via `~/.config/trm/config.toml`) default to `outline` with line ranges so agents drill into the exact slice they need.
  - When unsure, `trm read` shows the file's own text. An outline has a row for every run of lines that no declaration covers, so code its rules do not know is still named, and it is replaced by the file when it is not shorter. `-s` returns only declarations that define the name: a guess at a similar one looked like an answer.
  - `trm git status` lets Git leave out its own hints and reads nothing: until 0.3.43 it built a summary from the short form, which lacks the commit of a detached `HEAD`, the progress of a rebase and more. That costs about 30 tokens more per call, and more where hundreds of files changed.

## 5. Sandbox-Safe Telemetry Bridge (`/tmp` → `~/.local/share/trm`)

- **Finding:** Sandboxed agent shells (Codex and Antigravity) cannot write to `~/.local/share/trm/events.jsonl`. Additionally, on macOS `std::env::temp_dir()` (`$TMPDIR` under `/var/folders/...`) can differ between a sandboxed shell and the user's terminal.
- **Decision:** Write to `~/.local/share/trm/events.jsonl` when writable; if blocked by sandbox, spill silently to literal `/tmp/trm-telemetry-<uid>/events.jsonl` (writable in both sandboxes and the user's shell). When `trm stats`, `trm ui` or `trm audit` can write the main log folder, it moves the fallback file there as a separate `events.migrated-*.jsonl` file instead of appending it to `events.jsonl`, and moves an older release's `/tmp/trm-events-<user>.jsonl` the same way. Reports then file these records by day under `history/`. Anyone reading the logs by hand must include `history/`, those files and any fallback not yet moved. Telemetry I/O errors never fail a `trm` command.

## 6. Measure What Actually Matters (`net%`, Per-Session Misses, Per-Line Audit, Model Backfill)

- **Net vs. Gross (`trm stats`):** Gross byte reduction hides failed trims. `trm stats` correlates follow-up reads within 180s scoped to the **same `(agent, session, path)`**:
  - `outline` → narrow `-r` slice (`< 85%` of file) = **outline drill-down (hit)**.
  - Trimmed read → full `raw` re-read (or `rg` → `rg --all`/`--raw`) = **trim miss**, subtracting the wasted first read from `net%`.
- **Automatic model backfill:** Most agents don't export their active model name to child shells. `trm stats` resolves `model: "unknown"` automatically from each agent's session transcript using the logged `session` ID.
- **Per-line audit timestamps (`trm audit`):** Filtering only by session file `mtime` mixes pre-install turns into `--since 30m` windows. `trm audit` parses each turn's ISO-8601 `timestamp`/`created_at` so short windows reflect true live adoption.

## 7. Zero External Crates (Including `trm ui`) & TTY-Aware Output

- **Zero external crates.** The CLI uses the Rust standard library for JSONL parsing, ISO-8601 dates, ANSI styling, and terminal UI code. It builds offline with an installed Rust toolchain.
- **TTY-aware styling (`src/style.rs`):** Colors and Unicode progress bars activate only when stdout is a TTY and `NO_COLOR` is unset—agent tool calls and pipes always receive 100% plain text (zero ANSI escape tokens).

## 8. Search Hits Are Only the Matched Lines
- **Original finding:** Scanning 117 recent Codex sessions showed `rg → cat` (145×) + `rg → sed` (127×) = **272 occurrences in 7 days**—by far the #1 consecutive command pair. Every extra turn forces the model to re-read the entire conversation history (30k–80k input tokens). TRM first expanded 1–3 hits automatically.
- **Later evidence:** In December 2026, 63 automatic expansions in Codex, Antigravity and Claude Code transcripts rarely helped. Only 2 (3%) were followed by an edit inside the block without another read. 10 (16%) were followed by a read of the same code. 39 (62%) were followed by nothing that touched the file that turn. The blocks added 83 KB over the matched lines. Even crediting them with the whole gap in rereads against 20 plain-list searches (25% reread), they avoided an estimated 9–13 KB of reads. The comparison group was small and differed by agent and workload, so treat these numbers as directional.
- **Decision:** Show grouped matched lines, and nothing around them that was not asked for. Expansion was turned off by default and then removed: none of about 26,000 recorded calls used `--block`. An agent that wants the code asks for it: `trm read FILE -s SYMBOL`, `-r START-END`, or `rg -C`.

## 9. Scope & Non-Goals (Repo & Shell Traces Only)
- **In scope:** Deterministic, lossless/drill-down compaction of local repo & shell outputs — source files, code searches, directory trees, git status/diff/log, compiler/test runners, and plain-text logs (consecutive-line deduplication).
- **Out of scope (left unfiltered):** External documentation, web fetches/HTML, and local PDFs/specs. Stripping prose risks silently dropping requirements or edge cases.
