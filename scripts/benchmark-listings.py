#!/usr/bin/env python3
"""Print the README listing benchmark for a fixed synthetic checkout."""

import argparse
import os
from pathlib import Path
import subprocess
import tempfile


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("trm", type=Path, help="path to the TRM binary")
    trm = str(parser.parse_args().trm.resolve(strict=True))

    with tempfile.TemporaryDirectory(prefix="trm-listings-") as tmp:
        root = Path(tmp)
        repo = root / "repo"
        repo.mkdir()
        env = dict(os.environ, LC_ALL="C", TZ="UTC", TRM_NO_TELEMETRY="1")
        for key in ("RIPGREP_CONFIG_PATH", "CLICOLOR_FORCE", "CLICOLOR"):
            env.pop(key, None)
        env["TRM_HOME"] = str(root / "trm-home")

        def capture(*args):
            return subprocess.run(
                args, cwd=repo, env=env, check=True, stdout=subprocess.PIPE
            ).stdout

        (repo / ".ignore").write_text("target/\n", encoding="utf-8")
        for folder, count in (("src", 24), ("tests", 12), ("target/debug", 80)):
            directory = repo / folder
            directory.mkdir(parents=True)
            for index in range(count):
                path = directory / f"file_{index:03}.txt"
                path.write_bytes(b"fixture\n")
                os.utime(path, (946684800, 946684800))

        print(f"Measured with `{capture(trm, '--version').decode().strip()}`.")
        print()
        print("| Command | Native stdout | TRM stdout | Byte reduction |")
        print("|---|---:|---:|---:|")
        notices = []
        for command in (("ls", "-la", "src/"), ("find", "."), ("rg", "--files")):
            native = capture(*command)
            trimmed = capture(trm, *command)
            label = " ".join(("trm", *command))
            reduction = 100 * (len(native) - len(trimmed)) / len(native)
            print(f"| `{label}` | {len(native):,} B | {len(trimmed):,} B | {reduction:.1f}% |")
            for line in trimmed.decode("utf-8").splitlines():
                if line.startswith("[trm:"):
                    notices.append(f"- `{label}`: {line}")
        if notices:
            print("\nNotices from the measured output:\n")
            print("\n".join(notices))


if __name__ == "__main__":
    main()
