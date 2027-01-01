# Design decisions

Why `trm` works the way it does. Keep these rules unless new data speaks against them.

## 1. The native tool is the reference

- Agents type `trm` in front of the command they know. Rules that asked them to translate `sed -n '880,960p'` into another syntax were forgotten after 15 to 20 turns.
- Shorten a command only if its options, values and output are understood. Otherwise run the real tool with its arguments intact. Take `trm`'s own flags only where they cannot belong to the tool. The same goes for hooks.
- Every new or changed behavior gets a parity test on macOS and Ubuntu: same arguments, input and files, output compared byte for byte, and the exit status. One extra line on stderr is allowed, when the tool rejected a `trm` flag. Include a form that is passed through.
- No extra runtime dependencies and no external crates.

## 2. In doubt, exact output

- Output that a file or another command gets is always exact. Once, `trm rg … | wc -l` counted 69 shortened lines in place of 1,152. In 14 days of agent commands, 102 of 353 such pipelines gave a wrong result. Exact output costs about 1.4% more.
- A hidden or false line is worse than a saved token. `trm` leaves out only what it knows for certain, and never adds passed or failed tests up. Its own total of `cargo test` took 600 lines of code and could be wrong; Cargo's lines cost 8 tokens more per run.
- `-r` and `-s` print exact lines. Text without its comments broke the agents' edits and had to be read again. `-s` returns only declarations of that name: a guess at a similar one looked like an answer.
- Shortened output that is not smaller is replaced by the original. Exceptions: streamed builds, `trm git log`, and limits you set yourself.

## 3. Rules in every session, kept short

- Agents skip skills for quick shell commands, so `trm install` writes into the file each agent always loads. Every line costs tokens in every session: four lines for Codex, Claude Code and Antigravity, five for the others, heading included. Update this number when the block changes.
- Claude Code's rules do not name `grep` and `find`: its shell has its own.
- `rg` is named only if it is installed.

## 4. Search shows matches, nothing around them

`trm rg` once added the function around a match. Of 63 such additions, 2 led to an edit without another read, and 39 to nothing at all. They added 83 KB and saved an estimated 9 to 13 KB. An agent that wants the code asks with `-s`, `-r` or `rg -C`.

## 5. Measure honestly

- Savings are net: if an agent asks for the full output after a shortened one, the first one counts as a loss. A narrow range after an outline is the intended use, not a loss.
- Sandboxed agents cannot write to `~/.local/share/trm`, so records go to a fallback in literal `/tmp`, which both sides see; `$TMPDIR` can differ between them. A failure to record never fails a command.
- Adoption is measured by the time of each command, not by the age of the log file.

## 6. Scope

In scope: files, searches, listings, Git, builds, tests and logs. Out of scope: web pages, external documentation and PDFs. Cutting prose can drop a requirement without anyone noticing.
