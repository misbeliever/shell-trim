#!/usr/bin/env python3
"""Measure local TRM latency, input throughput and peak memory on fixed fixtures."""

import argparse
import math
import os
from pathlib import Path
import platform
import signal
import statistics
import subprocess
import sys
import tempfile
import threading
import time


MIB = 1024 * 1024
# ru_maxrss is in bytes on macOS and in KiB elsewhere
# shortcut: on Linux a child may inherit this script's own peak as a floor; checked on macOS
# only. If small cases all read alike there, spawn through a small helper
RSS_PER_MIB = MIB if sys.platform == "darwin" else 1024


def benchmark(root, trm, runs):
    # An inherited GIT_DIR would make the fixture checkout write to a real repository
    env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
    env.update(TRM_HOME=str(root), TRM_NO_TELEMETRY="1", LC_ALL="C", NO_COLOR="1")
    for key in ("TRM_CONFIG", "CLICOLOR_FORCE", "CLICOLOR"):
        env.pop(key, None)

    def run(command, stdin=None, cwd=root):
        # stdout stays a pipe: trm prints exact output when it is saved to a file
        with open(stdin or os.devnull, "rb") as source, tempfile.TemporaryFile() as errors:
            started = time.perf_counter_ns()
            process = subprocess.Popen(
                command, cwd=cwd, env=env, stdin=source, stdout=subprocess.PIPE, stderr=errors
            )
            # Not process.kill(): it may reap the child before wait4 reads its usage
            timer = threading.Timer(30, os.kill, (process.pid, signal.SIGKILL))
            timer.start()
            with process.stdout:
                output = process.stdout.read()
            # Per child: RUSAGE_CHILDREN would keep reporting the largest one so far
            _, status, usage = os.wait4(process.pid, 0)
            timer.cancel()
            elapsed = (time.perf_counter_ns() - started) / 1e9
            process.returncode = os.waitstatus_to_exitcode(status)
            errors.seek(0)
            stderr = errors.read()
        if process.returncode or stderr:
            raise RuntimeError(f"{command!r} exited {process.returncode}: {stderr!r}")
        return elapsed, output, usage.ru_maxrss / RSS_PER_MIB

    print(f"{run([trm, '--version'])[1].decode().strip()} on {platform.system()} {platform.machine()}")
    print(f"{runs} timed samples per case after three warm-up runs (stdout captured through a pipe).")
    print("| Case | Input bytes | Stdout bytes | Median ms | p95 ms | Input MiB/s | Peak RSS MiB |")
    print("|---|---:|---:|---:|---:|---:|---:|")

    def measure(label, command, source, check, **options):
        for _ in range(3):
            check(run(command, **options)[1])
        samples = []
        peak = 0
        for _ in range(runs):
            elapsed, output, rss = run(command, **options)
            check(output)
            samples.append(elapsed)
            peak = max(peak, rss)
        median = statistics.median(samples)
        p95 = sorted(samples)[math.ceil(0.95 * runs) - 1]
        throughput = f"{len(source) / MIB / median:.1f}" if source else "-"
        print(
            f"| {label} | {len(source):,} | {len(output):,} | {median * 1000:.2f} | "
            f"{p95 * 1000:.2f} | {throughput} | {peak:.1f} |"
        )

    def version(output):
        if not output.startswith(b"trm "):
            raise RuntimeError(f"Unexpected version output: {output!r}")

    measure("startup · trm --version", [trm, "--version"], b"", version)

    for name, bytes_wanted in (("10 KiB", 10 * 1024), ("1 MiB", MIB), ("10 MiB", 10 * MIB)):
        path = root / f"text-{bytes_wanted}.txt"
        line = b"fixture line " + b"x" * 50 + b"\n"
        source = line * (bytes_wanted // len(line))
        path.write_bytes(source)

        def exact(output):
            if output != source:
                raise RuntimeError(f"Exact read changed output for {path.name}")

        default = [trm, "read", path.name]
        expected = run(default)[1]
        if not expected or b"fixture line" not in expected:
            raise RuntimeError(f"Default read did not return fixture text for {path.name}")

        def default_output(output):
            if output != expected:
                raise RuntimeError(f"Default output varied for {path.name}")

        for label, command in (
            ("cat", ["cat", path.name]),
            ("trm cat", [trm, "cat", path.name]),
            ("trm read --raw", [trm, "read", "--raw", path.name]),
        ):
            measure(f"{name} · {label}", command, source, exact)
        measure(f"{name} · trm read", default, source, default_output)

    source = "".join(
        f"pub fn operation_{i:04d}() -> usize {{\n    let input = {i};\n"
        "    let result = input + 1;\n    result\n}\n"
        for i in range(2000)
    ).encode()
    (root / "outline.rs").write_bytes(source)

    def outline(output):
        if not (b"pub fn operation_0000" in output and b"pub fn operation_1999" in output):
            raise RuntimeError("Outline dropped a fixture declaration")
        if b"let result = input + 1;" in output or len(output) >= len(source):
            raise RuntimeError("The benchmark did not get a compact outline")

    measure("10,000 lines · trm read --outline", [trm, "read", "--outline", "outline.rs"], source, outline)

    lines = ["2026-01-01T00:00:00Z INFO worker ready\n"] * 100_000
    lines[50_000] = "2026-01-01T00:00:00Z ERROR the only failure\n"
    source = "".join(lines).encode()
    (root / "app.log").write_bytes(source)

    def logs(output):
        if b"ERROR the only failure" not in output or len(output) >= len(source):
            raise RuntimeError("Log trimming lost the error line or did not shorten")

    measure("100,000 lines · trm pipe --logs", [trm, "pipe", "--logs"], source, logs, stdin=root / "app.log")

    tree = root / "tree"
    source = b""
    for i in range(5000):
        path = tree / f"module_{i // 100:02d}" / f"file_{i:04d}.rs"
        path.parent.mkdir(parents=True, exist_ok=True)
        body = f"pub fn operation_{i:04d}() {{}}\n".encode()
        path.write_bytes(body)
        source += body
    # A git checkout, so that map lists files the way it does in a real repository
    for command in (["git", "init", "-q"], ["git", "add", "."]):
        subprocess.run(command, cwd=tree, env=env, check=True)

    def repo_map(output):
        if not (output.startswith(b"Repo map (5000 files)") and b"operation_0000" in output):
            raise RuntimeError(f"Unexpected map output: {output[:200]!r}")

    measure("5,000 files · trm map", [trm, "map"], source, repo_map, cwd=tree)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("trm", type=Path, help="path to a built TRM release binary")
    parser.add_argument("--runs", type=int, default=30, help="timed samples per case (default: 30)")
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("--runs must be positive")
    trm = str(args.trm.resolve(strict=True))
    with tempfile.TemporaryDirectory(prefix="trm-latency-") as directory:
        benchmark(Path(directory), trm, args.runs)


if __name__ == "__main__":
    main()
