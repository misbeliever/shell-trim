#!/usr/bin/env python3
"""Compare search and test output on synthetic fixtures, with correctness checks."""

import argparse
from collections import Counter
import os
from pathlib import Path
import re
import subprocess
import tempfile


def hits(output):
    """Read flat or grouped match rows for the benchmark's simple paths."""
    matches = Counter()
    group = None
    for line in output.decode().splitlines():
        header = re.fullmatch(r"(.+\.txt) \(\d+\)", line)
        if header:
            group = header[1]
            continue
        flat = re.fullmatch(r"(.+\.txt):(\d+):\s*(.*)", line)
        row = re.fullmatch(r"  (\d+):\s*(.*)", line)
        if flat:
            matches[flat.groups()] += 1
        elif row and group:
            matches[(group, *row.groups())] += 1
        else:
            raise RuntimeError(f"Unexpected search row or omission: {line!r}")
    return matches


def benchmark(root, trm):
    env = dict(
        os.environ, TRM_HOME=str(root), TRM_NO_TELEMETRY="1", LC_ALL="C",
        CARGO_TERM_COLOR="never", RUST_BACKTRACE="0",
    )
    for key in ("RIPGREP_CONFIG_PATH", "TRM_CONFIG", "TRM_QUIET_MS", "CLICOLOR_FORCE",
                "CARGO_BUILD_BUILD_DIR", "CARGO_TERM_QUIET"):
        env.pop(key, None)

    def run(*args, **overrides):
        return subprocess.run(args, cwd=root, env=dict(env, **overrides), capture_output=True, timeout=60)

    def report(label, result):
        size = len(result.stdout) + len(result.stderr)
        print(f"| {label} | {size:,} | {size / 4:,.1f} | {result.returncode} |")

    print(run(trm, "--version").stdout.decode().strip())
    print("| Case | Output bytes | Estimated tokens (4 B/token) | Exit |")
    print("|---|---:|---:|---:|")
    for files, repeats in ((2, 4), (3, 5), (5, 6), (8, 12), (16, 20)):
        paths = []
        expected = Counter()
        for index in range(files):
            name = f"component_{index:03d}_implementation.txt"
            paths.append(name)
            lines = [f"needle match {i}" for i in range(repeats)]
            (root / name).write_text("\n".join(lines) + "\n")
            expected.update((name, str(i), line) for i, line in enumerate(lines, 1))
        args = ("-n", "-H", "-F", "needle", *paths)
        for label, command in (
            ("grep", ("grep",)),
            ("trm grep", (trm, "grep")),
            ("trm rg --all", (trm, "rg", "--all", "--no-block")),
        ):
            result = run(*command, *args)
            if result.returncode or hits(result.stdout) != expected:
                raise RuntimeError(f"{label} changed the match set or status: {result.stderr!r}")
            report(f"{files} files × {repeats} hits, {label}", result)

    (root / "Cargo.toml").write_text('[package]\nname = "trim-fixture"\nversion = "0.1.0"\nedition = "2021"\n')
    (root / "src").mkdir()
    passing = "".join(f"#[test] fn passes_{i}() {{}}\n" for i in range(32))
    for failing in (False, True):
        (root / "src/lib.rs").write_text(
            passing + ('#[test] fn fails() { panic!("benchmark failure marker"); }\n' if failing else "")
        )
        expected_exit = 101 if failing else 0
        expected_summary = "test result: FAILED. 32 passed; 1 failed" if failing else "test result: ok. 32 passed; 0 failed"
        for label, command in (
            ("cargo test", ("cargo", "test", "--offline", "--lib")),
            ("cargo test | tail", ("sh", "-c", "cargo test --offline --lib | tail -n 10")),
            ("trm cargo test", (trm, "cargo", "test", "--offline", "--lib")),
        ):
            target = str(root / f"target-{failing}-{label}")
            result = run(*command, CARGO_TARGET_DIR=target)
            piped = label.endswith("tail")
            output = result.stdout + result.stderr
            if result.returncode != (0 if piped else expected_exit) or expected_summary.encode() not in output:
                raise RuntimeError(f"{label} produced unexpected status or summary: {output!r}")
            if failing and (b"benchmark failure marker" not in output or b"src/lib.rs:33:" not in output):
                raise RuntimeError(f"{label} dropped the failure diagnostic: {output!r}")
            report(f"{'Failing' if failing else 'Passing'} · {label}".replace("|", "&#124;"), result)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("trm", type=Path, help="path to a built TRM binary")
    trm = str(parser.parse_args().trm.resolve(strict=True))
    with tempfile.TemporaryDirectory(prefix="trm-claude-bench-") as directory:
        benchmark(Path(directory), trm)


if __name__ == "__main__":
    main()
