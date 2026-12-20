![trm — three highlighted lines emerge from a long log](assets/trm.svg)

# trm · shell-trim

**Give coding agents shorter shell output.** TRM groups search matches by file, outlines large source files, and keeps failing assertions visible in long test runs.

Run [`trm ui`](REFERENCE.md#terminal-dashboard) to see live commands, estimated token savings, and possible trim misses.

![Animated terminal showing TRM search, test output, and the trm ui dashboard](assets/demo.gif)

**Current optimization target — Astra 6.3.** When you switch models, use `trm stats --misses` to see which commands your agent retries for more context.

[Quick start](#quick-start) · [Examples](EXAMPLES.md) · [Command reference](REFERENCE.md) · [Benchmarks](REFERENCE.md#benchmarks) · [Changelog](CHANGELOG.md)

## Quick start

Install on macOS or Linux with Homebrew. No agent setup is required.

```sh
brew install misbeliever/tap/trm
trm ui
```

<details>
<summary>Build from source with Rust 1.88 or later (zero external crates)</summary>

```sh
git clone https://github.com/misbeliever/shell-trim.git
cd shell-trim
cargo build --release --locked
mkdir -p ~/.local/bin
install -m 755 target/release/trm ~/.local/bin/trm
```

Make sure `~/.local/bin` is on your `PATH`.

</details>

### Set up your agent

TRM can add instructions to **Codex, Claude Code, Antigravity, GitHub Copilot CLI, Pi, and Cursor**. Install [ripgrep](https://github.com/BurntSushi/ripgrep) first if you want `rg` in the instructions. System `grep` works without it.

```sh
trm install --dry-run    # Preview the files TRM would edit
trm install              # Update rules for detected agents
trm doctor               # Check PATH, rules, hooks, and configuration
```

Use `trm install --only codex` to target one agent. Rerun `trm install` after upgrades to refresh the rules. Hooks for Claude Code and Antigravity are opt-in. See [setup, backups, and removal](REFERENCE.md#agent-setup).

## What changes?

In a FreePaw Swift test run, the default 8 KiB preview cut off the failing assertion. TRM 0.3.26 reduced **14,943 bytes to 961 bytes** and kept the assertion, source location, and compared values. That’s a 93.6% reduction in output bytes for this run.

## Everyday commands

| Task | Try it |
| --- | --- |
| [Map a repository](REFERENCE.md#repository-map) | `trm map src --budget 400` |
| [Outline a large file](REFERENCE.md#reading-files) | `trm read src/pipe.rs --outline` |
| Read a function before editing | `trm read src/pipe.rs -s trim_logs` |
| Read an exact range | `trm read src/pipe.rs -r 20-40` |
| [Group matches by file](REFERENCE.md#searching-with-ripgrep) | `trm rg "trim_logs" src/` |
| [Explore a directory](REFERENCE.md#directory-listings) | `trm ls -la src/` or `trm find src -name '*.rs'` |
| [Review changes](REFERENCE.md#git) | `trm git diff` or `trm git log -5` |
| [Run tests](REFERENCE.md#builds-and-tests) | `trm cargo test` or `trm swift test` |
| [Inspect a long log](REFERENCE.md#piped-output) | `docker logs api 2>&1 \| trm pipe --logs` |

### When you need the full output

Omission notices tell you what was left out. Use `--all` to lift supported limits or `--raw` for native output. For pipelines that need exact bytes, use the native command or put `--raw` immediately after the TRM subcommand.

```sh
trm rg --all "trim_logs" src/
trm git --raw diff | tee changes.patch
```

Ordinary file redirects preserve the requested output. [Claude Code task captures](REFERENCE.md#commands) are a special case. Plain `trm pipe` passes text through unchanged. Use `--logs` for logs or `--summary` to preview JSON and tables.

## Measure savings locally

```sh
trm stats -s 7d --misses   # Estimated savings and possible retries
trm ui                     # Live dashboard
trm audit -s 24h           # Check agent adoption in local transcripts
```

TRM estimates tokens from byte counts and adjusts savings for likely retries. A retry can also be deliberate. [Read how estimates work](REFERENCE.md#savings-and-retries).

Usage records stay local and can include file paths. Set `TRM_NO_TELEMETRY=1` to disable logging. See [stored data](REFERENCE.md#local-telemetry), [audit and export](REFERENCE.md#audits-and-reports), and [configuration](REFERENCE.md#configuration).

## Development

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
```

[Design decisions](DESIGN.md) · [Release guide](RELEASING.md) · [MIT license](LICENSE)
