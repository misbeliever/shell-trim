#!/usr/bin/env python3
"""Measure local TRM read latency and input throughput on fixed fixtures."""

import argparse
import math
import os
from pathlib import Path
import platform
import statistics
import subprocess
import tempfile
import time


MIB = 1024 * 1024


def benchmark(root, trm, runs):
    env = dict(os.environ, TRM_HOME=str(root), TRM_NO_TELEMETRY="1", LC_ALL="C", NO_COLOR="1")
    for key in ("TRM_CONFIG", "CLICOLOR_FORCE", "CLICOLOR"):
        env.pop(key, None)

    def run(command):
        started = time.perf_counter_ns()
        result = subprocess.run(command, cwd=root, env=env, capture_output=True, timeout=30)
        elapsed = (time.perf_counter_ns() - started) / 1e9
        if result.returncode or result.stderr:
            raise RuntimeError(f"{command!r} exited {result.returncode}: {result.stderr!r}")
        return elapsed, result.stdout

    print(f"{run([trm, '--version'])[1].decode().strip()} on {platform.system()} {platform.machine()}")
    print(f"{runs} timed samples per case after three warm-up runs (stdout captured through a pipe).")
    print("| Case | Input bytes | Stdout bytes | Median ms | p95 ms | Input MiB/s |")
    print("|---|---:|---:|---:|---:|---:|")

    def measure(label, command, source, check):
        for _ in range(3):
            _, output = run(command)
            check(output)
        samples = []
        for _ in range(runs):
            elapsed, output = run(command)
            check(output)
            samples.append(elapsed)
        median = statistics.median(samples)
        p95 = sorted(samples)[math.ceil(0.95 * runs) - 1]
        print(
            f"| {label} | {len(source):,} | {len(output):,} | {median * 1000:.2f} | "
            f"{p95 * 1000:.2f} | {len(source) / MIB / median:.1f} |"
        )

    for size in (1, 10):
        path = root / f"text-{size}mib.txt"
        line = b"fixture line " + b"x" * 50 + b"\n"
        source = line * (size * MIB // len(line))
        path.write_bytes(source)

        def exact(output):
            if output != source:
                raise RuntimeError(f"Exact read changed output for {path.name}")

        default = [trm, "read", path.name]
        _, expected = run(default)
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
            measure(f"{size} MiB · {label}", command, source, exact)
        measure(f"{size} MiB · trm read", default, source, default_output)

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
