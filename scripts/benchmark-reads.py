#!/usr/bin/env python3
"""Compare total output for fixed source-reading tasks, including follow-ups."""

import argparse
import os
from pathlib import Path
import subprocess
import tempfile


def benchmark(root, trm):
    env = dict(os.environ, TRM_HOME=str(root), TRM_NO_TELEMETRY="1")
    env.pop("TRM_CONFIG", None)

    def run(*args):
        return subprocess.run(
            [trm, *args], cwd=root, env=env, stdin=subprocess.DEVNULL,
            capture_output=True, check=True, timeout=30,
        ).stdout

    source = b""
    targets = {}
    ranges = {}
    for i in range(24):
        name = f"renderRow{i}"
        body = (
            f"func {name}() -> String {{\n"
            + "".join(f'    let field{j} = "row {i}, field {j}"\n' for j in range(14))
            + f'    return "Rendered row {i}: " + field0\n}}\n'
        ).encode()
        first = source.count(b"\n") + 1
        last = first + len(body.splitlines()) - 1
        ranges[name] = f"{first}-{last}"
        targets[name] = body
        source += body + b"\n"
    (root / "Launcher.swift").write_bytes(source)

    def totals(outputs):
        size = sum(map(len, outputs))
        # TRM's Swift/C-like byte heuristic, rounded separately for each output.
        tokens = sum((len(output) * 10 + 37) // 38 for output in outputs)
        return f"{size:,} B / {tokens:,} est. tok"

    def report(task, baseline, candidate):
        saved = 100 * (1 - sum(map(len, candidate)) / sum(map(len, baseline)))
        print(f"| {task} | {totals(baseline)} | {totals(candidate)} | {saved:.1f}% |")

    exact = run("cat", "Launcher.swift")
    assert exact == source
    outline = run("read", "Launcher.swift", "--outline")
    print("| Task | Whole file(s) | Outline + reads or reuse | Bytes saved |")
    print("|---|---:|---:|---:|")
    for names in [("renderRow5",), ("renderRow5", "renderRow19", "renderRow23")]:
        outputs = [outline]
        for index, name in enumerate(names):
            assert f"func {name}()".encode() in outline
            assert targets[name] in exact
            symbol = run("read", "Launcher.swift", "-s", name)
            assert targets[name].rstrip(b"\n") in symbol
            selected = run("read", "Launcher.swift", "-r", ranges[name])
            assert selected == targets[name]
            outputs.append(symbol if index == 0 else selected)
        report(f"Find and read {len(names)} declaration(s)", [exact], outputs)

    header = b"".join(f"// API entry {i}\nvoid entry{i}(void);\n".encode() for i in range(30))
    (root / "SDK.h").write_bytes(header)
    first = run("cat", "SDK.h")
    second = run("cat", "SDK.h")
    assert first == second == header
    report("Reuse an unchanged header", [first, second], [first])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("trm", nargs="?", type=Path, default=Path("target/release/trm"))
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="trm-benchmark-reads-") as directory:
        benchmark(Path(directory), str(args.trm.resolve()))
