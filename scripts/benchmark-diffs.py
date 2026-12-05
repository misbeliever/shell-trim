#!/usr/bin/env python3
"""Measure `trm git diff` on many small files and long lines, and simulate two possible limits."""

import argparse
import os
from pathlib import Path
import subprocess
import tempfile

BUDGET = 600  # simulated total line budget
WIDTH = 500  # simulated line width limit, in characters
MARK = "CHANGED_VALUE"


def total_limit(text):
    """Whole files until the budget is spent, then one line for each remaining file."""
    sections = []
    for line in text.splitlines():
        if line.startswith("=== ") or not sections:
            sections.append([])
        sections[-1].append(line)
    out, full = [], False
    for section in sections:
        full = full or bool(out) and len(out) + len(section) > BUDGET
        if not full:
            out += section
            continue
        name = section[0].strip("= ")
        # TRM keeps the /dev/null header of a new or deleted file; it is not a changed line
        body = [line for line in section if line not in ("--- /dev/null", "+++ /dev/null")]
        added = sum(line.startswith("+") for line in body)
        removed = sum(line.startswith("-") for line in body)
        out.append(f"… {name} +{added}/-{removed}: trm git diff --cached -- {name}")
    return "\n".join(out) + "\n"


def width_limit(text):
    return "".join(
        f"{line[:WIDTH]}… (+{len(line) - WIDTH} chars)\n" if len(line) > WIDTH else f"{line}\n"
        for line in text.splitlines()
    )


def numbered(count, tag="value"):
    return "".join(f"let {tag}_{n} = {n};\n" for n in range(count))


def minified(value):
    return '{"pad":"' + "x" * 30000 + f'","key":"{value}","tail":"' + "y" * 10000 + '"}\n'


# label, files before the change (None: all new), files after
CASES = [
    *(
        (f"{files} new files x {lines} lines", None, {f"f{i}.rs": numbered(lines) for i in range(files)})
        for files, lines in ((5, 100), (10, 100), (30, 100), (60, 100), (150, 100), (60, 20))
    ),
    *(
        (f"1 new line of {size:,} chars", None, {"data.json": "x" * size + "\n"})
        for size in (500, 2000, 40000)
    ),
    ("50 new lines of 1,000 chars", None, {"data.json": ("x" * 1000 + "\n") * 50}),
    ("1 value changed in a 40K line", {"data.json": minified("old")}, {"data.json": minified(MARK)}),
]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("trm", type=Path, help="path to the TRM binary")
    trm = str(parser.parse_args().trm.resolve(strict=True))

    with tempfile.TemporaryDirectory(prefix="trm-diffs-") as tmp:
        root = Path(tmp)
        # An inherited GIT_DIR would send the fixture commits to a real repository
        env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
        env.update(LC_ALL="C", TRM_NO_TELEMETRY="1", TRM_HOME=str(root / "trm-home"))
        env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")

        def capture(repo, *args):
            return subprocess.run(
                args, cwd=repo, env=env, check=True, stdout=subprocess.PIPE
            ).stdout.decode("utf-8")

        print(f"Measured with `{capture(root, trm, '--version').strip()}`. Bytes of stdout.")
        print(f"Limits are simulated on TRM output: {BUDGET} lines in total, {WIDTH} chars a line.")
        print()
        print("| Case | Native | TRM | Smaller | + total limit | + width limit |")
        print("|---|---:|---:|---:|---:|---:|")
        hidden = []
        for index, (label, before, after) in enumerate(CASES):
            repo = root / str(index)
            repo.mkdir()
            git = ("git", "-c", "user.name=t", "-c", "user.email=t@t")
            capture(repo, *git, "init", "-q")
            for files, commit in ((before, True), (after, False)):
                for name, content in (files or {}).items():
                    (repo / name).write_text(content, encoding="utf-8")
                if files:
                    capture(repo, *git, "add", "-A")
                    if commit:
                        capture(repo, *git, "commit", "-qm", "before")
            native = capture(repo, "git", "diff", "--cached")
            default = capture(repo, trm, "git", "diff", "--cached")
            outputs = (default, total_limit(default), width_limit(default))
            size = len(native.encode())
            trimmed, total, width = (len(text.encode()) for text in outputs)
            saved = lambda n: f"{100 * (size - n) / size:.0f}%"
            print(
                f"| {label} | {size:,} | {trimmed:,} | {saved(trimmed)} "
                f"| {total:,} ({saved(total)}) | {width:,} ({saved(width)}) |"
            )
            if MARK in native:
                shown = ["yes" if MARK in text else "NO" for text in outputs]
                hidden.append(f"- {label}: change visible in TRM {shown[0]}, total limit {shown[1]}, width limit {shown[2]}")
        print()
        print("\n".join(hidden))


if __name__ == "__main__":
    main()
