#!/usr/bin/env python3
"""Compare two TRM versions on what agents really ran on this machine.

Takes read-only commands, long outputs and test runs from Claude Code's transcripts, runs
the real tool, the old and the new TRM on each, and lists every line of the real tool that

  gone      the old version shows and the new one does not
  unsaid    the new version does not show, without saying that it left something out

and for `trm read` with an outline or `-s`, which no real tool prints, every line that

  added     the new version shows and the old one does not

Read each line before a release: a change can be intended, but none may be a surprise.
Not noticed: another order, a wrong line number, or a missing line or file name that also
stands elsewhere in the output.
Nothing leaves the machine. The full list quotes your own files and commands.
"""

import argparse
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import random
import re
import shlex
import subprocess
import tempfile
import time

KINDS = ("read", "rg", "grep", "ls", "find", "git status", "git log", "git show", "git diff")
UNSAFE = re.compile(r"--(pre|output|ext-diff|hostname-bin)|-(exec|delete|ok|fprint|fls)")
TRM_ONLY = re.compile(r"--(all|raw|no-stats|(max|per-file|max-chars)(=\d+)?)$")
NOTICE = re.compile(r"\[trm|… \(\+|\[\+\d+ chars\]")
# Left out without a notice on purpose; REFERENCE.md says so
KNOWN = re.compile(r'\s*\(use "git|no changes added|nothing added|(index|---|\+\+\+|diff --git) ')
ERROR = re.compile(r"error|fail|fatal|panic|exception|killed|denied|not found|traceback|✘|✗", re.I)
NO_ERROR = re.compile(r"\b0 (failed|failures|errors)|test result: ok|\.\.\. ok$", re.I)
CUT = re.compile(r"(?:\[\+\d+ chars\] …)?(.{20,}?)(?:… \[\+\d+ chars\].*|…)?")
ROW = re.compile(r"\s*(L?\d+(-\d+)?[|:-]|\d+\t)")
# What rg and grep write before a line: `a.rs:12:` or `a.rs:`, `12:` or `12-`, `a.rs-12-`
PLACES = [re.compile(form) for form in (r"[^:]*:\d+:", r"[^\s:]*[./][^\s:]*:", r"\d+[:-]", r".*?-\d+-")]
HUNG = "none, it hung"
REPLAY = '#!/bin/sh\ncat "$REPLAY_TEXT"\nexit "$REPLAY_STATUS"\n'


def commands(line, cwd):
    """The simple read-only commands of a shell line, as (kind, folder, arguments)."""
    for part in re.split(r"\s*(?:&&|;|\n)\s*", line):
        try:
            args = shlex.split(part)
        except ValueError:
            continue
        if args[:1] == ["cd"] and len(args) == 2:
            cwd = os.path.normpath(os.path.join(cwd, os.path.expanduser(args[1])))
            continue
        args = args[args[:1] == ["trm"]:]
        # Quoted characters are data, the rest is work for a shell
        bare = re.sub(r"'[^']*'|\"[^\"$`]*\"", "", part)
        if not args or re.search(r"[|<>$`*?~{}()\\&\[#]", bare) or not os.path.isdir(cwd):
            continue
        kind = " ".join(args[: 1 + (args[0] == "git")])
        if kind in KINDS and not any(UNSAFE.match(arg) for arg in args):
            yield kind, cwd, tuple(args)


def collect(days):
    """Distinct commands and long outputs of the last days."""
    found, texts = set(), set()

    def visit(value, cwd):
        if isinstance(value, list):
            for item in value:
                visit(item, cwd)
        elif isinstance(value, dict):
            if value.get("name") == "Bash":
                found.update(commands(value.get("input", {}).get("command", ""), cwd))
            elif value.get("type") in ("tool_result", "text"):
                visit(value.get("content") or value.get("text"), cwd)
        elif isinstance(value, str) and value.count("\n") >= 140 and "[trm" not in value:
            texts.add(value)

    root = Path.home() / ".claude/projects"
    since = time.time() - days * 86400
    recent = lambda paths: (path for path in paths if path.stat().st_mtime > since)
    for path in recent(root.rglob("*.jsonl")):
        with path.open(errors="replace") as lines:
            for line in lines:
                if '"tool_' in line:
                    try:
                        record = json.loads(line)
                    except ValueError:
                        continue
                    message = record.get("message")
                    if isinstance(message, dict):
                        visit(message.get("content"), record.get("cwd") or "/")
    for path in recent(root.rglob("tool-results/*.txt")):
        if path.stat().st_size < 2_000_000:
            visit(path.read_text(errors="replace"), "/")
    for text in texts:
        yield "pipe --logs", "/", text
        if re.search(r"^running \d+ tests?$", text, re.M) and "test result:" in text:
            yield "cargo test", "/", text
        if re.search(r"^(Test Suite '|. Test run started)", text, re.M):
            yield "swift test", "/", text
    yield from found


class Runner:
    def __init__(self, scratch):
        self.scratch = scratch
        self.env = dict(
            os.environ, TRM_NO_TELEMETRY="1", TRM_HOME=str(scratch / "home"),
            TRM_CONFIG=str(scratch / "none.toml"), GIT_OPTIONAL_LOCKS="0", GIT_PAGER="cat",
        )
        for name in ("cargo", "swift"):
            program = scratch / "bin" / name
            program.parent.mkdir(exist_ok=True)
            program.write_text(REPLAY)
            program.chmod(0o755)

    def run(self, args, cwd, text=None, **env):
        # Without a path, `rg` searches a pipe instead of the folder
        stdin = {"stdin": subprocess.DEVNULL} if text is None else {"input": text}
        try:
            done = subprocess.run(
                args, cwd=cwd, env=dict(self.env, **env), timeout=5, **stdin,
                stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            )
        except subprocess.TimeoutExpired:
            return HUNG, ""
        return done.returncode, done.stdout.decode("utf-8", "replace")

    def compare(self, item, versions):
        """(real output, old, new), each as (status, text), or None if it cannot be run."""
        kind, cwd, what = item
        try:
            if isinstance(what, str):
                text = what.encode("utf-8", "replace")
                if kind == "pipe --logs":
                    return [(0, what)] + [self.run([v, "pipe", "--logs"], cwd, text) for v in versions]
                file = tempfile.NamedTemporaryFile(dir=self.scratch, delete=False)
                with file:
                    file.write(text)
                status = 101 if "test result: FAILED" in what else 0
                env = dict(
                    REPLAY_TEXT=file.name, REPLAY_STATUS=str(status),
                    PATH=f"{self.scratch / 'bin'}:{os.environ['PATH']}",
                )
                return [(status, what)] + [self.run([v, *kind.split()], cwd, **env) for v in versions]
            real = self.real_read(what, cwd) if kind == "read" else self.real_tool(what)
            if real is None:
                return None
            real = self.run(real, cwd)
            return None if real[0] == HUNG else [real] + [self.run([v, *what], cwd) for v in versions]
        except (OSError, ValueError):
            return None

    @staticmethod
    def real_tool(args):
        """Without TRM's own options, which the real tools do not know."""
        real, skip = [], False
        for arg in args:
            # `git log --all` is Git's own option
            own = TRM_ONLY.match(arg) and not (arg == "--all" and "log" in real)
            if not own and not skip:
                real.append(arg)
            skip = bool(own) and arg in ("--max", "--per-file", "--max-chars")
        return real

    @staticmethod
    def real_read(args, cwd):
        """The lines of a range, or the whole file for everything else."""
        files = [arg for arg in args[1:] if os.path.isfile(os.path.join(cwd, arg))]
        if len(files) != 1:
            return None
        lines = line_range(args)
        return ["sed", "-n", lines, files[0]] if lines else ["cat", files[0]]


def line_range(args):
    """`5,9p` for a read whose only option is `-r 5-9`: `sed` prints the same lines."""
    asked = " ".join(arg for arg in args if arg.startswith("-") or arg[:1].isdigit())
    lines = re.fullmatch(r"(?:--raw )?-r (\d+)-(\d+)", asked)
    return lines and f"{lines[1]},{lines[2]}p"


def missing(kind, args, real, shown):
    """The lines of the real output that TRM's output does not have in any form."""
    squeeze = lambda text: " ".join(text.split())
    rows, cut = set(), []
    for line in shown.splitlines():
        row = squeeze(ROW.sub("", line, count=1))
        rows.update((squeeze(line), row))
        if "…" in row and (part := CUT.fullmatch(row)):
            cut.append(part[1])
    everything = squeeze(shown)
    for line in dict.fromkeys(real.splitlines()):
        text = squeeze(line)
        forms = [text]
        if kind in ("ls", "find"):
            forms.append(re.split("[/ ]", text.rstrip("/"))[-1])
        # `src/a.rs:12:text`, whose file TRM names once above its rows
        if kind in ("rg", "grep"):
            forms += [text[m.end():].strip() for place in PLACES if (m := place.match(text))]
        if not text or any(form in rows for form in forms):
            continue
        # A name stands in a list, and a long line can be cut
        if any(form and form in everything for form in forms):
            continue
        if len(text) > 100 and any(part in text for part in cut):
            continue
        yield line


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawTextHelpFormatter)
    parser.add_argument("old", type=Path, help="TRM binary of the last release")
    parser.add_argument("new", type=Path, help="TRM binary to release")
    parser.add_argument("--days", type=int, default=14, help="how far to look back (default 14)")
    parser.add_argument("--sample", type=int, default=150, help="most inputs of a kind (default 150)")
    parser.add_argument("--show", type=int, default=5, help="lines to print of a kind (default 5)")
    options = parser.parse_args()
    versions = [str(options.old.resolve(strict=True)), str(options.new.resolve(strict=True))]

    kinds = defaultdict(list)
    for item in collect(options.days):
        kinds[item[0]].append(item)
    random.seed(1)
    items = []
    for kind in sorted(kinds):
        kinds[kind].sort(key=repr)
        items += random.sample(kinds[kind], min(options.sample, len(kinds[kind])))

    count, found = Counter(), defaultdict(list)
    with tempfile.TemporaryDirectory(prefix="trm-compare-") as scratch:
        runner = Runner(Path(scratch))
        with ThreadPoolExecutor(max(2, (os.cpu_count() or 4) // 2)) as pool:
            results = pool.map(lambda item: runner.compare(item, versions), items)
            for (kind, cwd, what), result in zip(items, results):
                if result is None:
                    count["skipped"] += 1
                    continue
                (status, real), (old_status, old), (new_status, new) = result
                count[kind, "runs"] += 1
                for name, text in (("real", real), ("old", old), ("new", new)):
                    count[kind, name] += len(text.encode())
                label = f"{cwd}$ trm {shlex.join(what)}" if isinstance(what, tuple) else what[:60]
                if new_status not in (status, old_status) or new_status != old_status:
                    note = f"real {status}, old {old_status}, new {new_status}"
                    found[kind, "status"].append((True, label, note))
                lost = list(missing(kind, what, real, new))
                before = set(missing(kind, what, real, old)) if lost else set()
                # An outline, a log and a test run are shorter by design
                exact = isinstance(what, tuple) and (kind != "read" or line_range(what))
                if kind == "read" and not exact:
                    known = set(old.splitlines())
                    for line in new.splitlines():
                        if line not in known:
                            found[kind, "added"].append((False, label, line))
                said = not exact or NOTICE.search(new) or new_status != status
                for line in lost:
                    bad = bool(ERROR.search(line)) and not NO_ERROR.search(line)
                    if line not in before:
                        found[kind, "gone"].append((bad, label, line))
                    if not said and not KNOWN.match(line):
                        found[kind, "unsaid"].append((bad, label, line))

    print(f"{'':12}{'runs':>6}{'real':>12}{'old':>12}{'new':>12}  status  gone  (errors)  unsaid  added")
    for kind in sorted(kinds):
        size = [f"{count[kind, name]:>12,}" for name in ("real", "old", "new")]
        gone = found[kind, "gone"]
        print(
            f"{kind:12}{count[kind, 'runs']:>6}{''.join(size)}{len(found[kind, 'status']):>8}"
            f"{len(gone):>6}{sum(bad for bad, *_ in gone):>10}{len(found[kind, 'unsaid']):>8}"
            f"{len(found[kind, 'added']):>7}"
        )
    print(f"{count['skipped']} inputs left out: the real tool cannot run them here")
    report = Path(tempfile.gettempdir()) / "trm-compare.txt"
    with report.open("w") as file:
        for (kind, what), lines in sorted(found.items()):
            # Lines that look like errors first
            lines.sort(key=lambda entry: not entry[0])
            for number, (bad, label, line) in enumerate(lines):
                print(f"{kind}\t{what}\t{'error' if bad else ''}\t{label!r}\t{line}", file=file)
                if number < options.show:
                    print(f"\n{kind}, {what}: {label!r}\n    {line[:160]}", end="")
    print(f"\n\nAll of them: {report}")


if __name__ == "__main__":
    main()
