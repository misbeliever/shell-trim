![trm — three highlighted lines emerge from a long log](assets/trm.svg)

# trm · shell-trim

**Give coding agents shorter shell output.** TRM groups search matches by file, outlines large source files, and keeps failing assertions visible in long test runs.

![Animation with real output: cargo test prints 1,355 bytes and trm cargo test 521, with the failure kept. Then trm read, trm rg, and the live trm ui dashboard with made-up calls of three agents](assets/demo.gif)

Passed tests and progress go. The failure, its location, the compared values and the totals stay:

![Left: everything cargo test prints, with the lines trm keeps in bright text. Right: what trm cargo test prints: the failed test, its assertion and Cargo's own totals.](assets/before-after.svg)

[`trm ui`](REFERENCE.md#dashboard-and-reports) shows live commands, estimated savings and possible trim misses.

**Current optimization target — Astra 6.3.** When you switch models, use `trm stats --misses` to see which commands your agent retries for more context.

[Quick start](#quick-start) · [Reference](REFERENCE.md) · [Changelog](CHANGELOG.md)

## Quick start

Install on macOS or x86-64 Linux with Homebrew, then [set up your agent](#set-up-your-agent).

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

TRM can add instructions to **Codex, Claude Code, Antigravity, GitHub Copilot CLI, Pi, and Cursor**. Homebrew installs [ripgrep](https://github.com/BurntSushi/ripgrep) too. If you built from source, install it first to get `rg` in the instructions. System `grep` works without it.

```sh
trm install --dry-run    # Preview the files TRM would edit
trm install              # Update rules for detected agents
trm doctor               # Check PATH, rules, hooks, and configuration
```

Use `trm install --only codex` to target one agent. Rerun `trm install` after upgrades to refresh the rules. Hooks for Claude Code and Antigravity are opt-in. See [agent setup](REFERENCE.md#agent-setup).

## Everyday commands

| Task | Try it |
| --- | --- |
| [Map a repository](REFERENCE.md#repository-map) | `trm map src --budget 400` |
| [Outline a large file](REFERENCE.md#reading-files) | `trm read src/pipe.rs --outline` |
| Read a function before editing | `trm read src/pipe.rs -s trim_logs` |
| Read an exact range | `trm read src/pipe.rs -r 20-40` |
| [Group matches by file](REFERENCE.md#searching) | `trm rg "pub fn" src/` |
| [Explore a directory](REFERENCE.md#what-is-shortened) | `trm ls -la src/` or `trm find src -name '*.rs'` |
| [Review changes](REFERENCE.md#what-is-shortened) | `trm git diff` or `trm git log` |
| [Run tests](REFERENCE.md#builds-and-logs) | `trm cargo test` or `trm swift test` |
| [Inspect a long log](REFERENCE.md#builds-and-logs) | `docker logs api 2>&1 \| trm pipe --logs` |

### When you need the full output

Omission notices tell you what was left out. Use `--all` to lift supported limits or `--raw` for native output. Output that another command reads (`trm rg x | wc -l`) is exact without either.

```sh
trm rg --all "pub fn" src/
trm git --raw diff | tee changes.patch
```

[When output is exact](REFERENCE.md#when-output-is-exact)

## Measure savings locally

```sh
trm stats -s 7d --misses   # Estimated savings and possible retries
trm ui                     # Live dashboard
trm audit -s 24h           # Check agent adoption in local transcripts
```

Usage records stay on your computer and can include file paths. Set `TRM_NO_TELEMETRY=1` to record nothing. See [what the numbers mean](REFERENCE.md#dashboard-and-reports), [stored data](REFERENCE.md#stored-data) and [configuration](REFERENCE.md#configuration).

## Development

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
```

[Design decisions](DESIGN.md) · [Release guide](RELEASING.md) · [MIT license](LICENSE)
