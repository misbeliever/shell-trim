# TRM reference

`trm --help` lists every option. This page says what `trm` shortens, when output is exact, and what it changes and stores on your computer.

[Agent setup](#agent-setup) · [What is shortened](#what-is-shortened) · [When output is exact](#when-output-is-exact) · [Commands](#commands) · [Dashboard and reports](#dashboard-and-reports) · [Stored data](#stored-data) · [Configuration](#configuration)

## Agent setup

```sh
trm install --dry-run      # show what would change
trm install                # add the rules for every agent found
trm install --only codex   # codex | agy | claude | copilot | pi | cursor
trm install --hook         # also add the hooks for Claude Code and Antigravity
trm doctor                 # check PATH, rules, hooks and configuration
trm uninstall              # remove the rules and hooks
```

| Agent | Rule file |
| --- | --- |
| Codex | `~/.codex/AGENTS.md` |
| Antigravity | `~/.gemini/config/GEMINI.md` |
| Claude Code | `~/.claude/CLAUDE.md` |
| GitHub Copilot CLI | `~/.copilot/copilot-instructions.md` |
| Pi | `~/.pi/agent/AGENTS.md` |
| Cursor | `~/.cursor/rules/trm.mdc` (some desktop versions also need it under **Settings → Rules → User Rules**) |

- `trm` edits only its own block, between `<!-- trm:start -->` and `<!-- trm:end -->`. Before it replaces or removes one, it saves the file beside it as `<file>.trm-backup-…`.
- Run `trm install` again after an upgrade, or after installing ripgrep.
- If you use `CODEX_HOME` or `CLAUDE_CONFIG_DIR`, set it for `install`, `doctor` and `uninstall` alike.

**Hooks are optional.** They put `trm` in front of commands that the agent typed without it; in Antigravity, `grep` also gets a limit of 50 lines. They change nothing in a line with a pipe or a redirect to a file. They leave a command as typed if it has a variable or an unquoted pattern such as `*.rs`, or if `trm` would not shorten it. In Claude Code they leave `grep` and `find` alone, because those are Claude's own tools. In its Auto mode they act only on lines with a build, a test run, `git diff`, `git show` or `git log`.

## What is shortened

| Command | What a reader gets | How to get the rest |
| --- | --- | --- |
| `trm read FILE` | Up to 260 lines: the file. Longer, or Markdown, JSON and YAML from 10 KiB on: an outline with line ranges, unless there is little to list | `-s NAME`, `-r 40-80`, `--raw` |
| `trm rg x` | Matches grouped by file: 6 for each of several files, 50 in total, about 180 characters a line | `--all`, `--raw`, `--max N` |
| `trm ls` | The first 80 names; with `-l` names and sizes, without permissions, owners and dates | `--all` for more names, `--raw` for the columns |
| `trm find DIR …` | Paths grouped by folder, 80 at most. In a longer list, build and Git folders are left out first | `--all`, `--raw` |
| `trm git status` | Everything but Git's hints | `--raw` |
| `trm git log` | The newest 20 commits, one line each | `trm git log -20`, `trm git --raw log` |
| `trm git diff`, `show` | Shorter headers, one line for a lock or generated file, 120 lines of each file | `trm git --all diff`, `trm git --raw diff` |
| `trm cargo build`, `check`, `clippy`, `test` | No progress and no passed tests. Errors, warnings, failures and Cargo's totals stay | `trm cargo --raw test` |
| `trm cargo fmt --check` | The names of files that need formatting | `trm cargo --raw fmt --check` |
| `trm swift build`, `test` | No progress and no passed tests | `trm swift --raw test` |
| `cmd \| trm pipe --logs` | Equal neighbouring lines merged. Above 120 lines: the start, the end, and lines that look like errors | leave out `--logs` |

**Exact:** `trm cat`, `head`, `tail`, `sed`, `swiftc`, `cmd | trm`, and `trm grep` without a limit. Any other form, such as `trm git log -5` or `trm rg -c x`, runs the real tool.

What is left out is announced in the output, with few exceptions: progress, passed tests, Git's hints and the header lines of a diff.

## When output is exact

Output is shortened only for a reader. If another program or a file gets it, every byte is there.

```mermaid
flowchart TD
  A["trm rg x, trm git diff, trm read FILE, …"] --> B{"Where does the output go?"}
  B -- "a terminal" --> S["Shortened"]
  B -- "a pipe the agent reads" --> S
  B -- "another command: trm rg x | wc -l" --> E["Exact"]
  B -- "a file: trm rg x > out" --> E
  B -- "not certain" --> E
```

- The file in which Claude Code collects the output of a command counts as a reader.
- A script that runs `trm` and reads its output looks like an agent. Add `--raw` there.
- What you ask for yourself still applies: `trm rg --max 5 x > out` writes 5 matches.

## Commands

Put `--raw`, `--all` and `--no-stats` right after the tool's name, as in `trm cargo --raw test`. Later in the line they can belong to the tool itself.

### Reading files

```sh
trm read src/app.rs                     # the file, or an outline if it is long
trm read src/app.rs -s finish           # the exact lines of a function, type or heading
trm read src/app.rs -r 1-20 -r 150-175  # exact lines
trm read events.jsonl -r 1-5 -c 300     # a look at very long lines
trm read src/a.rs src/b.rs              # several files
```

```mermaid
flowchart TD
  A["trm read FILE"] --> C{"AGENTS.md, CLAUDE.md, GEMINI.md or SKILL.md?"}
  C -- "yes" --> W["The whole file"]
  C -- "no" --> D{"Markdown, JSON or YAML from 10 KiB on?"}
  D -- "yes" --> O["Outline with line ranges"]
  D -- "no" --> E{"How many lines?"}
  E -- "up to 260" --> W
  E -- "more" --> F{"A language with outlines?"}
  F -- "yes" --> O
  F -- "no" --> W
```

- **Languages with outlines:** Swift, Rust, TypeScript and JavaScript, Python, Go, C, C++, Objective-C, Java, C#, Kotlin, Markdown, JSON and YAML.
- With fewer than three entries, or if the outline would not be shorter, you usually get the whole file.
- In a whole file, very long lines are cut and equal lines of a log are merged, both with a mark.
- `-r` and `-s` print lines unchanged, so they are safe to edit from.
- `-s` also takes a Markdown heading or a JSON or YAML key. In YAML the key can be a path, such as `-s jobs.build`.

### Searching

- `trm rg` takes ripgrep's options. With one it does not shorten, such as `-c`, `-o` or `--json`, or with `RIPGREP_CONFIG_PATH` set, it runs `rg` itself.
- Long lines are cut around their first match: `40:[+212 chars] …text… [+95 chars]`.
- `trm grep` runs the real `grep`. Give a limit before its own options: `trm grep --max 50 -rn foo .`.

### Builds and logs

- Test runs with `--nocapture` or `--show-output` are not shortened.
- `trm pipe --logs` knows failures by words such as `error` or `failed`. If it names none, that does not prove there was none.

### Repository map

`trm map` prints the folders, entry points and main declarations of a repository in about 600 tokens (`--budget N` for another size).

`trm map on` adds a line to the checkout's `AGENTS.md` that asks agents to run it at the start of a session, and to its `CLAUDE.md` if Claude Code has instructions of its own there; `trm map off` removes it, and `trm map` then refuses to run in that checkout. **Careful:** if you had only `CLAUDE.md`, Pi then reads the new `AGENTS.md` in its place.

## Dashboard and reports

`trm ui` shows all of this live. Keys: `1`–`6` or `Tab` for the tabs, `w` for the time window, `p` to pause, `r` to refresh, `q` to quit. `trm ui live` opens on that tab. Without a terminal, or with `--once`, it prints all rows of the tab instead, so an agent can read what you see.

| Tab | Shows | More as text |
| --- | --- | --- |
| Overview | Savings by command, and adoption | `trm stats`, `trm audit -m` |
| Agents | Savings by agent and model | `trm stats -a -m` |
| Misses | Outputs that were asked for again in full, and commands run without `trm` | `trm stats --misses`, `trm audit -b` |
| Live | The latest 120 commands | `trm ui live --once` |
| Context | What agents load before the first turn: rules, skills, MCP servers | `trm audit --context` |
| Recommend | Settings to change; `Enter` applies one | `trm stats --recommend` |

Without `-s`, `trm ui` shows 24 hours, `trm audit` 7 days and `trm stats` everything. Give them the same window, such as `-s 24h`, before you compare.

**What the numbers mean**

- **Savings** come from what `trm` recorded. Tokens are estimated from bytes, and one call counts for at most 64 KB of raw output, because agents cut long results themselves.
- **A possible miss** is a shortened output that the same agent asked for again in full within 180 seconds. What the first one cost is taken off the savings.
- **Adoption** is the share of commands that ran through `trm`, of those it could have shortened. Piped commands and exact output are counted apart. It comes from the agents' own session logs on your computer (Codex, Claude Code, Antigravity, Copilot CLI, Pi and FreePaw), which `trm` only reads. Sessions that Codex has compressed cannot be read, and the reports say how many.

**MCP servers:** `trm audit --context` starts nothing. `--probe-mcp` starts the servers of your own agent configuration to measure them. Servers that a project's files define run only if you name them with `--approve-mcp <name>`.

## Stored data

Everything stays on your computer, in `~/.local/share/trm/`.

| What | Kept |
| --- | --- |
| One record for each command: time, agent, session, model, file path or kind of command, and sizes. For `ls` and `find` also their arguments | 90 days (`history_days`; `0` keeps them) |
| Sums for each day, without paths or session names | For good |

- Search patterns of `rg` and `grep` are never stored.
- In a sandbox that blocks this folder, records wait in `/tmp/trm-telemetry-<user id>/` until the next report collects them.
- `TRM_NO_TELEMETRY=1` records nothing. `trm stats --reset` deletes everything.

## Configuration

`~/.config/trm/config.toml`, or the file `TRM_CONFIG` names. These are the defaults:

```toml
small_lines = 80          # trm read leaves shorter files as they are, below the two byte limits
minified_bytes = 12288    # short files this large get their very long lines cut
outline_lines = 260       # longer files become an outline
outline_bytes = 10240     # the same for Markdown, JSON and YAML; 0 turns it off
rg_max_total = 50
rg_per_file = 6
rg_max_chars = 180
reread_window_secs = 180  # how long a second request counts as a possible miss
history_days = 90
```

`trm doctor` names every line that has no effect.
