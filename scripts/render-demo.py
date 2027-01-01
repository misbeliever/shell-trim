#!/usr/bin/env python3
"""Draw the README pictures from real output of a small fixture.

    python3 scripts/render-demo.py target/release/trm

Needs Cargo, Git and ripgrep. Writes assets/before-after.svg and assets/demo.gif (on macOS, with
Swift) below --out (default: the repository). Look at `git diff` afterwards.
"""

import argparse
from datetime import datetime, timezone
import fcntl
from html import escape
import json
import os
from pathlib import Path
import pty
import re
import select
import shutil
import struct
import subprocess
import sys
import tempfile
import termios
import time

COLORS = {"1": "#f4f8fa", "2": "#7d8b99", "38;5;42": "#55e8b8", "38;5;80": "#72d4e8",
          "38;5;208": "#ff9f43", "38;5;214": "#ffbe55", "38;5;203": "#ff6b6b",
          "38;5;196": "#ff6b6b"}
TEXT, DIM, KEPT, CW, LH = "#d5dee6", "#56646f", "#55e8b8", 7.4, 17
COLS, ROWS = 112, 34  # of the terminal the dashboard runs in
MODELS = {"claude": "claude-sonnet-5-6", "codex": "gpt-6.3-astra", "agy": "gemini-2.5-pro"}


def text(x, y, s, color, bold=False):
    """Text of a fixed width, so columns stay straight in any monospace font."""
    if not s.strip():
        return ""
    lead = len(s) - len(s.lstrip(" "))
    s, x = s.strip(" "), x + lead * CW
    weight = ' font-weight="700"' if bold else ""
    return (f'<text x="{x:.1f}" y="{y}" fill="{color}"{weight} '
            f'textLength="{len(s) * CW:.1f}" xml:space="preserve">{escape(s)}</text>')


def svg(width, height, title, desc, body):
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {height}" '
            f'width="{width}" height="{height}" role="img" aria-labelledby="t d" '
            'font-family="ui-monospace,SFMono-Regular,Menlo,Consolas,monospace" font-size="12">\n'
            f'<title id="t">{escape(title)}</title>\n<desc id="d">{escape(desc)}</desc>\n'
            f'<rect width="{width}" height="{height}" rx="12" fill="#0b141e"/>\n'
            + "\n".join(filter(None, body)) + "\n</svg>\n")


def size(data):
    return f"{len(data.encode()):,} bytes"


def saved(native, short):
    return f"{100 * (1 - len(short.encode()) / len(native.encode())):.0f}% fewer bytes"


def before_after(native, short):
    """Native output on the left, with the lines trm keeps lit; trm's output on the right."""
    cols, kept = 60, set(short.splitlines())
    left, right = native.rstrip("\n").splitlines(), short.strip("\n").splitlines()
    half = int(cols * CW + 32)
    height = 64 + LH * max(len(left), len(right)) + 16
    cut = lambda s: s if len(s) <= cols else s[: cols - 1] + "…"
    body = [text(20, 30, f"$ cargo test   {size(native)}", "#ff9f43", True),
            text(half + 20, 30, f"$ trm cargo test   {size(short)}, {saved(native, short)}",
                 KEPT, True),
            f'<path d="M{half} 16V{height - 16}" stroke="#263643"/>']
    for i, line in enumerate(left):
        lit = line.strip() and line in kept
        body.append(text(20, 60 + i * LH, cut(line), TEXT if lit else DIM))
    for i, line in enumerate(right):
        body.append(text(half + 20, 60 + i * LH, cut(line), TEXT))
    return svg(half * 2, height, "cargo test and trm cargo test",
               "Left: all lines Cargo prints, those that trm keeps are bright. Right: what trm "
               "prints: the failing test, its assertion and Cargo's totals.", body)


def spans(raw):
    """(row, column, text, color, bold, background) of each colored part of a frame."""
    for row, line in enumerate(raw.replace("\r", "").rstrip("\n").split("\n")):
        col, color, bold, back = 0, TEXT, False, None
        for part in re.split(r"(\x1b\[[0-9;]*m)", line):
            code = re.fullmatch(r"\x1b\[([0-9;]*)m", part)
            if code:
                codes = code[1]
                color, bold, back = TEXT, codes.startswith("1"), None
                if "48;5;208" in codes:
                    color, back = "#0b141e", COLORS["38;5;208"]
                elif codes not in ("0", ""):
                    color = COLORS.get(codes.removeprefix("1;"), TEXT)
            elif part:
                yield row, col, part, color, bold, back
                col += len(part)


def live_screens(command, steps, **options):
    """The screen of a running `trm ui` after each step: what to do, and what then shows."""
    outer, inner = pty.openpty()
    fcntl.ioctl(inner, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))
    ui = subprocess.Popen(command, stdin=inner, stdout=inner, stderr=inner, **options)
    os.close(inner)
    seen, screens = b"", []
    try:
        for act, expected in steps:
            act(outer)
            deadline = time.monotonic() + 30
            while True:
                painted = re.findall(r"\x1b\[\?2026h\x1b\[H(.*?)\x1b\[J\x1b\[\?2026l",
                                     seen.decode(errors="ignore"), re.S)
                screen = painted[-1].replace("\x1b[K", "") if painted else ""
                if re.search(expected, re.sub(r"\x1b\[[0-9;]*m", "", screen)):
                    break
                if time.monotonic() > deadline:
                    sys.exit(f"trm ui never showed {expected!r}:\n{screen}")
                if select.select([outer], [], [], 0.2)[0]:
                    seen += os.read(outer, 65536)
            screens.append(screen)
            seen = b""
    finally:
        ui.terminate()
        ui.wait()
        os.close(outer)
    return screens


def movie(scenes, screens):
    """Frames for draw-gif.swift: commands being typed and their output, then the dashboard."""
    frames = []

    def add(title, seconds, raw):
        frames.append({"title": title, "seconds": seconds, "spans": [
            dict(zip(("row", "col", "text", "color", "bold", "back"), span)) for span in spans(raw)]})

    def typed(title, command, below=""):
        prompt = "\x1b[38;5;208m❯\x1b[0m "
        for end in range(0, len(command), 3):
            add(title, 0.08, f"{prompt}\x1b[1m{command[:end]}\x1b[0m▏")
        add(title, 0.5, f"{prompt}\x1b[1m{command}\x1b[0m▏")
        return f"{prompt}\x1b[1m{command}\x1b[0m\n\n{below}"

    for title, command, output, mark, note, seconds in scenes:
        lines = [line[:COLS] for line in output.strip("\n").split("\n")]
        room = ROWS - 4
        if len(lines) > room:  # a real terminal would have scrolled: show the flood, then its end
            typed(title, command)
            for end in range(6, len(lines), 6):
                add(title, 0.12, "\n".join(f"\x1b[2m{line}\x1b[0m" for line in lines[:end][-ROWS:]))
            shown = "\n".join(f"\x1b[2m{line}\x1b[0m" for line in lines[-room - 2:])
        else:
            shown = typed(title, command, "\n".join(lines))
        add(title, seconds, f"{shown}\n\n{mark} \x1b[2m{note}\x1b[0m")
    typed("trm ui", "trm ui")
    for title, screen, seconds in screens:
        add(title, seconds, screen)
    return {"cols": COLS, "rows": ROWS, "frames": frames}


def fixture(repo):
    """A crate with 15 passing tests and a failing one, and a long module."""
    (repo / "src").mkdir(parents=True)
    (repo / "Cargo.toml").write_text('[package]\nname = "shop"\nversion = "0.1.0"\n'
                                     'edition = "2021"\n')
    names = ["add", "cancel", "capture", "close", "discount", "export", "find", "invoice",
             "merge", "open", "refund", "reserve", "ship", "split", "tax"]
    code = ["//! Orders of the shop.", "", "#[derive(Debug, PartialEq)]", "pub struct Order {",
            "    pub id: u32,", "    pub cents: i64,", "}", ""]
    for n, name in enumerate(names):
        code += [f"/// Work out the {name} step of an order.", f"pub fn {name}(order: &Order) -> i64 {{",
                 "    let mut cents = order.cents;"]
        code += [f"    cents += {step} * i64::from(order.id % {step + 2});" for step in range(1, 15)]
        code += [f"    cents + {n}", "}", ""]
    (repo / "src/orders.rs").write_text("\n".join(code))
    tests = [f"    #[test]\n    fn {name}_keeps_the_total() {{\n        let order = Order {{ id: 0, cents: 500 }};\n"
             f"        assert_eq!(orders::{name}(&order), {500 + n});\n    }}\n"
             for n, name in enumerate(names)]
    tests.append("    #[test]\n    fn total_includes_tax() {\n        let order = Order { id: 0, cents: 500 };\n"
                 "        assert_eq!(orders::tax(&order), 595, \"19% tax is missing\");\n    }\n")
    (repo / "src/lib.rs").write_text("pub mod orders;\n\n#[cfg(test)]\nmod tests {\n"
                                     "    use crate::orders::{self, Order};\n\n" + "\n".join(tests) + "}\n")
    (repo / ".gitignore").write_text("target/\n")


def transcripts(home):
    """Made-up sessions of two agents: what the dashboard counts as adoption."""
    now = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.000Z")
    calls = ["trm cargo test", "trm read src/orders.rs", "trm rg Order src", "trm git diff",
             "trm read src/lib.rs -r 1-20", "trm ls -la src", "git status", "cat Cargo.toml"]
    codex = [{"type": "turn_context", "payload": {"model": MODELS["codex"]}}]
    codex += [{"type": "response_item", "payload": {
        "type": "function_call", "name": "shell_command", "call_id": f"c{n}",
        "arguments": json.dumps({"command": call})}} for n, call in enumerate(calls)]
    claude = [{"type": "assistant", "sessionId": "demo", "message": {
        "id": f"m{n}", "role": "assistant", "model": MODELS["claude"], "content": [
            {"type": "tool_use", "id": f"t{n}", "name": "Bash", "input": {"command": call}}]}}
        for n, call in enumerate(calls[:6] + ["trm git status", "trm rg cents src", "rg tax src"])]
    for path, entries in (
        (".codex/sessions/2027/01/01/rollout-2027-01-01T00-00-00-demo.jsonl", codex),
        (".claude/projects/shop/demo.jsonl", claude),
    ):
        (home / path).parent.mkdir(parents=True)
        (home / path).write_text("".join(json.dumps({"timestamp": now} | entry) + "\n" for entry in entries))


def draw_movie(target, root, trm, env, run, native, short):
    """assets/demo.gif: three commands, then a live dashboard over calls of three agents."""
    home = root / "user"
    repo = home / "shop"
    shutil.copytree(root / "shop", repo)
    source, lock = repo / "src/orders.rs", repo / "Cargo.lock"  # something for `git diff`
    source.write_text(source.read_text().replace("cents + 14", "cents * 119 / 100"))
    lock.write_text(lock.read_text() + "".join(
        f'\n[[package]]\nname = "dep{n}"\nversion = "1.0.{n}"\n' for n in range(12)))
    transcripts(home)
    env = env | {"HOME": str(home), "TRM_HOME": str(home), "TERM": "xterm-256color"}

    def call(agent, *command):
        run(trm, *command, cwd=repo, **env | {"TRM_AGENT": agent, "TRM_MODEL": MODELS[agent],
                                             "TRM_SESSION": f"demo-{agent}"})

    log, events = home / ".local/share/trm/events.jsonl", []
    for agent, command in [
        ("codex", "ls -la src"), ("claude", "read src/orders.rs"), ("claude", "read src/orders.rs -s tax"),
        ("agy", "cargo test"), ("codex", "rg Order src"), ("codex", "read src/orders.rs -r 209-227"),
        ("claude", "cargo test"), ("agy", "read src/lib.rs"), ("codex", "git log"),
        ("agy", "read src/orders.rs"), ("claude", "rg cents src"), ("claude", "git status"),
        ("codex", "cargo test"),
    ]:
        call(agent, *command.split())
        # Taken out one by one, as many share a second and a search moves older records
        for path in log.parent.rglob("*.jsonl"):
            events += map(json.loads, path.read_text().splitlines())
            path.unlink()
    # The calls took seconds; spread them over the last hours
    now = int(time.time())
    for age, event in enumerate(reversed(events), 1):
        event["ts"] = now - 60 * age * age - 90
    log.write_text("".join(json.dumps(event, separators=(",", ":")) + "\n" for event in events))

    press = lambda key: lambda outer: os.write(outer, key)
    screens = live_screens([trm, "ui"], [
        (lambda _: None, r"Audit at"),
        (press(b"2"), r"(?i)by agent"),
        (press(b"4"), r"\d+m ago"),
        (lambda _: call("claude", "git", "diff"), r"\d+s ago .*git"),
    ], cwd=repo, env=env)
    screens = [re.sub(r"Audit at [\d:]+ UTC", "Audit at 12:00:00 UTC",
                      re.sub(r"\b\d+s ago", "1s ago", screen)) for screen in screens]
    search = ["rg", "-n", "--sort", "path", "Order", "src"]
    large = "src/orders.rs"
    native_search, short_search = run(*search), run(trm, *search)
    native_read, short_read = run("cat", large), run(trm, "read", large)
    note = lambda before, after: f"{size(before)} → {size(after)}, {saved(before, after)}"
    good, plain = "\x1b[38;5;42m✓\x1b[0m", "\x1b[38;5;214m→\x1b[0m"
    frames = movie([
        ("cargo test, without trm", "cargo test", native, plain, f"{size(native)} for the agent to read", 1.6),
        ("trm cargo test", "trm cargo test", short, good, f"{note(native, short)}. The failure stays", 3.5),
        ("trm read", f"trm read {large}", short_read, good, f"{note(native_read, short_read)}. -s refund prints one function", 3),
        ("trm rg", f"trm {' '.join(search)}", short_search, good, note(native_search, short_search), 2.5),
    ], list(zip(("trm ui: Overview", "trm ui: Agents", "trm ui: Live", "trm ui: Live, a command just ran"),
                screens, (3.5, 2.5, 2, 3.5))))
    (root / "frames.json").write_text(json.dumps(frames))
    target.parent.mkdir(parents=True, exist_ok=True)
    subprocess.run(["swift", str(Path(__file__).resolve().with_name("draw-gif.swift")),
                    str(root / "frames.json"), str(target)], check=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("trm", type=Path, help="path to the TRM binary")
    parser.add_argument("--out", type=Path, default=Path(__file__).resolve().parent.parent)
    args = parser.parse_args()
    trm = str(args.trm.resolve(strict=True))

    with tempfile.TemporaryDirectory(prefix="trm-demo-") as tmp:
        root = Path(tmp).resolve()
        repo, home = root / "shop", root / "home"
        fixture(repo)
        home.mkdir()
        keep = ("PATH", "CARGO_HOME", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN")
        env = {key: os.environ[key] for key in keep if key in os.environ}
        env.setdefault("CARGO_HOME", str(Path.home() / ".cargo"))
        env.setdefault("RUSTUP_HOME", str(Path.home() / ".rustup"))
        env |= {"HOME": str(home), "TRM_HOME": str(home), "LC_ALL": "en_US.UTF-8", "TZ": "UTC",
                "RUST_TEST_THREADS": "1", "CARGO_TERM_COLOR": "never", "TRM_AGENT": "codex",
                "TRM_MODEL": MODELS["codex"], "TRM_SESSION": "demo", "GIT_CONFIG_GLOBAL": "/dev/null",
                "GIT_AUTHOR_NAME": "Demo", "GIT_AUTHOR_EMAIL": "demo@example.invalid",
                "GIT_COMMITTER_NAME": "Demo", "GIT_COMMITTER_EMAIL": "demo@example.invalid"}

        def run(*command, cwd=repo, **more):
            """stdout and stderr in the order printed, without what differs on every run."""
            out = subprocess.run(command, cwd=cwd, env=env | more, stdin=subprocess.DEVNULL,
                                 stdout=subprocess.PIPE, stderr=subprocess.STDOUT).stdout.decode()
            out = out.replace(str(root), "/work")
            out = re.sub(r" *Blocking waiting for file lock .*\n", "", out)  # another Cargo is running
            out = re.sub(r"(in |\()\d+\.\d+s", r"\g<1>0.01s", out)
            out = re.sub(r"\b[0-9a-f]{16}\b", "0123456789abcdef", out)
            return re.sub(r"(thread '[^']+') \(\d+\)", r"\1", out)

        for step in (("init", "-q"), ("add", "."), ("commit", "-qm", "Start")):
            run("git", *step)
        run("cargo", "generate-lockfile", "--offline")
        run("git", "add", ".")
        run("git", "commit", "-qm", "Lock")
        run("cargo", "test", "--no-run")  # both runs below then start from the same build
        touch = lambda: os.utime(repo / "src/lib.rs")
        touch()
        native = run("cargo", "test")
        touch()
        short = run(trm, "cargo", "test")
        if sys.platform == "darwin" and shutil.which("swift"):
            draw_movie(args.out / "assets/demo.gif", root, trm, env, run, native, short)
        else:
            print("assets/demo.gif is left as it is: drawing it needs macOS and Swift", file=sys.stderr)

    (args.out / "assets").mkdir(parents=True, exist_ok=True)
    (args.out / "assets/before-after.svg").write_text(before_after(native, short), encoding="utf-8")


if __name__ == "__main__":
    main()
