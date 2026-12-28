#!/usr/bin/env python3
"""Replay Codex sessions and count lines `trm read -r` leaves out that the agent never saw.

`trm` leaves out lines it printed earlier in a session, but cannot see that Codex cut
them, that a script did not pass them on, or that Codex later compacted them away.
Codex's session files hold both what a command printed and what the agent received.

Reads the session files only, and prints counts. `--examples N` also prints file paths.
"""

import argparse
import collections
from concurrent.futures import ProcessPoolExecutor
from datetime import datetime
import json
import os
from pathlib import Path
import random
import re
import shlex
import subprocess
import tempfile
import time

TTL = 15 * 60
MAX_RANGES = 32
NOTE = re.compile(r"\[trm: lines (\d+)-(\d+) unchanged; use (?:--raw|-r \d+-\d+) to reprint\]")
CUT = re.compile(r"…\d+ (?:tokens|chars) truncated…")
RULES = {"agents.md", "claude.md", "gemini.md", "skill.md", "copilot-instructions.md"}


# --- The rules of src/read_delta.rs and src/read.rs -------------------------------------


def mark_seen(ranges, start, end, at):
    out = []
    for s, e, t in ranges:
        if e < start or s > end:
            out.append((s, e, t))
            continue
        if s < start:
            out.append((s, start - 1, t))
        if e > end:
            out.append((end + 1, e, t))
    return sorted([*out, (start, end, at)])


def left_out(ranges, start, end, size, now):
    """The runs of lines `trm read -r start-end` replaces with a note."""
    runs = []
    for s, e, t in ranges:
        first, last = max(s, start), min(e, end)
        if first > last or not 0 <= now - t <= TTL:
            continue
        if runs and runs[-1][-1][1] + 1 == first:
            runs[-1].append((first, last, t))
        else:
            runs.append([(first, last, t)])
    if len(runs) == 1 and runs[0][0][0] == start and runs[0][-1][1] == end:
        return []
    kept = []
    for run in runs:
        a, b = run[0][0], run[-1][1]
        note = f"[trm: lines {a}-{b} unchanged; use -r {a}-{b} to reprint]\n"
        if len(note) < sum(size(n) for n in range(a, b + 1)):
            kept.append(run)
    return kept


class Memory:
    """What trm remembers of one file in one session, and the text behind it."""

    def __init__(self):
        self.ranges, self.lines = [], {}

    def read(self, start, text, now, skip, source, confirmed=None):
        """Replay one read. Returns the lines left out, each with where it was last shown."""
        end = start + len(text) - 1
        known = {n: line for n, line in enumerate(text, start) if line is not None}
        if any(n in self.lines and self.lines[n][0] != line for n, line in known.items()):
            self.ranges, self.lines = [], {}  # the file changed
        known.update({n: self.lines[n][0] for n in range(start, end + 1) if n not in known and n in self.lines})
        out = []
        live = [r for r in self.ranges if 0 <= now - r[2] <= TTL]
        runs = left_out(live, start, end, lambda n: len(known.get(n, "").encode()) + 1, now) if skip else []
        seen = live
        if confirmed is None:
            seen = mark_seen(seen, start, end, now)
        else:
            for n in confirmed:
                seen = mark_seen(seen, n, n, now)
            seen = join(seen)
        again = set()
        for run in runs:
            for a, b, t in run:
                seen = mark_seen(seen, a, b, t)
                for n in range(a, b + 1):
                    again.add(n)
                    if n in self.lines:
                        out.append((n, *self.lines[n]))
        if len(seen) > MAX_RANGES:
            seen = sorted(sorted(seen, key=lambda r: (-r[2], r[0]))[:MAX_RANGES])
        self.ranges = seen
        for n, line in known.items():
            # Unconfirmed lines keep the earlier read that did show them
            if n not in again and (confirmed is None or n in confirmed or n not in self.lines):
                self.lines[n] = (line, source)
        return out


def join(ranges):
    out = []
    for s, e, t in ranges:
        if out and out[-1][1] + 1 == s and out[-1][2] == t:
            out[-1] = (out[-1][0], e, t)
        else:
            out.append((s, e, t))
    return out


# --- Commands and their output ----------------------------------------------------------


def commands(script):
    """The commands of a script as (words, piped), or None when it is not simple shell."""
    if "<<" in script:
        return None
    try:
        lexer = shlex.shlex(script, posix=True, punctuation_chars="();<>|&\n")
        lexer.whitespace, lexer.whitespace_split, lexer.commenters = " \t\r", True, ""
        tokens = list(lexer)
    except ValueError:
        return None
    out, words, piped = [], [], False
    for token in [*tokens, ";"]:
        if token and set(token) <= set("();|&\n"):
            pipe = token in ("|", "|&")
            if words:
                out.append((words, piped or pipe))
            words, piped = [], pipe
        else:
            words.append(token)
    return out


def range_read(words):
    """(kind, path, first, last) for a command that prints exact lines of one file."""
    if words[0] == "trm" and words[1:2] == ["sed"]:
        words = words[1:]
    if words[:2] == ["sed", "-n"] and len(words) == 4:
        found = re.fullmatch(r"(\d+)(?:,(\d+))?p", words[2])
        if found and "$" not in words[3]:
            return "sed", words[3], int(found[1]), int(found[2] or found[1])
    if words[:2] != ["trm", "read"]:
        return None
    kind, path, span, rest = "plain", None, None, words[2:]
    while rest:
        word = rest.pop(0)
        if word == "--raw":
            kind = "raw"
        elif word in ("-r", "--range") and rest:
            span = rest.pop(0)
        elif word.startswith("-r") and word[2:3].isdigit():
            span = word[2:]
        elif word.startswith("--range="):
            span = word[8:]
        elif word == "--no-stats":
            pass
        elif word.startswith("-") or path:
            return None
        else:
            path = word
    found = re.fullmatch(r"(\d+)-(\d+)", span or "")
    if not path or not found or "$" in path or int(found[1]) < 1:
        return None
    return kind, path, int(found[1]), int(found[2])


def take(lines, at, first, last):
    """Lines `first..=last` printed from `lines[at]` on: (text, notes, next). None: left out."""
    text, notes = [], []
    n = first
    while n <= last and at < len(lines):
        note = NOTE.fullmatch(lines[at])
        if note and int(note[1]) == n and int(note[2]) <= last:
            text += [None] * (int(note[2]) - n + 1)
            notes.append((n, int(note[2])))
            n = int(note[2]) + 1
        else:
            text.append(lines[at])
            n += 1
        at += 1
    return text, notes, at


def printed_reads(script, cwd, output):
    """The range reads of a command with the lines each printed, as far as they can be told
    apart: from the start on, while every command before is a read, `cd` or `echo`."""
    parts = commands(script)
    lines = output.split("\n")
    if lines and lines[-1] == "":
        lines.pop()
    found, missed, at = [], 0, 0
    for i, (words, piped) in enumerate(parts or []):
        read = range_read(words)
        if at is None or piped or any(w.strip("<>&") == "" for w in words):
            missed += read is not None and not piped
            at = None
        elif words[0] == "cd" and len(words) == 2 and "$" not in words[1]:
            cwd = os.path.join(cwd, os.path.expanduser(words[1]))
        elif words[0] in ("echo", "printf") and len(words) == 2 and at < len(lines):
            literal = words[1].replace("\\n", "\n").strip("\n")
            blank = len(words[1].replace("\\n", "\n")) - len(words[1].replace("\\n", "\n").lstrip("\n"))
            at += blank
            at = at + 1 if at < len(lines) and lines[at] == literal else None
        elif read:
            kind, path, first, last = read
            text, notes, after = take(lines, at, first, last)
            # The last command prints to the end: anything left over means a wrong guess
            if not text or (i + 1 == len(parts) and after != len(lines)):
                missed += 1
                at = None
                continue
            at = after
            path = os.path.normpath(os.path.join(cwd, os.path.expanduser(path)))
            found.append((kind, path, first, text, notes))
        else:
            at = None
    return found, missed


def visible(block, text):
    """Which lines of `block` the agent received. A line counts with its neighbours, so a
    lone `}` elsewhere in the text is not taken for it."""
    whole = "\n".join(line or "" for line in block)
    if whole.strip() in text:
        return [True] * len(block)
    pieces = ["\n" + piece + "\n" for piece in CUT.split(text)]
    if "\\n" in text:  # printed as JSON
        plain = re.sub(r'\\(["\\/nt])', lambda m: {"n": "\n", "t": "\t"}.get(m[1], m[1]), text)
        pieces += ["\n" + piece + "\n" for piece in CUT.split(plain)]
    size = min(3, len(block))
    ok = [False] * len(block)
    filled = [i for i, line in enumerate(block) if (line or "").strip()]
    for i in range(len(block) - size + 1):
        window = "\n" + "\n".join(line or "" for line in block[i : i + size]) + "\n"
        forms = [window]
        # A script may have trimmed the ends of the output
        if filled and i <= filled[0] < i + size - 1:
            forms.append("\n" + window.lstrip())
        if filled and i < filled[-1] < i + size:
            forms.append(window.rstrip() + "\n")
        if any(form in piece for form in forms for piece in pieces):
            ok[i : i + size] = [True] * size
    return ok


# --- Sessions ---------------------------------------------------------------------------


def text_of(value):
    if isinstance(value, str):
        return value
    if isinstance(value, list):
        return "\n".join(text_of(v) for v in value)
    if isinstance(value, dict):
        return text_of(value.get("text") or value.get("content") or value.get("output") or "")
    return ""


def seconds(stamp):
    return datetime.fromisoformat(stamp.replace("Z", "+00:00")).timestamp()


def load(path):
    """Calls, commands, file edits and compactions of a session, in order."""
    calls, opened, events = [], {}, []
    with open(path, errors="replace") as rows:
        for row in rows:
            if not any(k in row for k in ('tool_call', 'function_call', '"CommandExecution"', '"FileChange"', '"compaction"')):
                continue
            try:
                row = json.loads(row)
                at, item = seconds(row["timestamp"]), row["payload"]
            except (ValueError, KeyError):
                continue
            kind = item.get("type")
            if kind in ("custom_tool_call", "function_call"):
                opened[item.get("call_id")] = at
            elif kind in ("custom_tool_call_output", "function_call_output"):
                calls.append((opened.pop(item.get("call_id"), at), at, text_of(item.get("output"))))
            elif kind == "compaction":
                events.append((at, "compaction", None))
            elif kind == "item_completed":
                item = item.get("item") or {}
                if item.get("type") in ("CommandExecution", "FileChange"):
                    events.append((at, item["type"], item))
    return calls, events


def replay(path):
    calls, events = load(path)
    counts, skips, ids = collections.Counter(), [], set()
    # What really happened, then today's rules on: plain reads, and every range read
    real, plain, every, safe = ({} for _ in range(4))
    compactions = []
    for at, kind, item in events:
        if kind == "compaction":
            compactions.append(at)
            safe.clear()
            continue
        if kind == "FileChange":
            for name, change in (item.get("changes") or {}).items():
                for memory in (real, plain, every, safe):
                    memory.pop(name, None)
                    memory.pop((change or {}).get("move_path"), None)
            continue
        output, script = item.get("aggregated_output") or "", item.get("command") or []
        if not output or not script or item.get("id") in ids:
            continue
        ids.add(item.get("id"))
        script = script[-1]
        if "trm read" not in script and "sed -n" not in script:
            continue
        cwd = (item.get("cwd") or "").removeprefix("file://")
        reads, missed = printed_reads(script, cwd, output)
        counts["reads not placed"] += missed
        if not reads:
            continue
        duration = item.get("duration") or {}
        began = at - duration.get("secs", 0) - duration.get("nanos", 0) / 1e9
        got = [c for c in calls if c[0] <= at and c[1] >= began]
        if not any(c[0] <= at <= c[1] for c in calls):
            got += [c for c in calls if c[0] > at][:1]  # finished between two calls
        text = "\n".join(c[2] for c in got)
        cut = bool(CUT.search(text)) or "Warning: truncated output" in text
        for index, (mode, name, first, lines, notes) in enumerate(reads):
            counts["reads"] += 1
            counts[f"reads {mode}"] += 1
            counts["reads in a cut call"] += cut
            if os.path.basename(name).lower() in RULES:
                continue
            # A note stands in the output where its lines were
            shown = []
            i = 0
            for a, b in [*notes, (first + len(lines), 0)]:
                part = lines[i : a - first]
                shown += visible(part, text) if part else []
                shown += [False] * (b - a + 1) if b else []
                i = b - first + 1 if b else i
            size = sum(len(line.encode()) + 1 for line in lines if line is not None)
            counts["bytes"] += size
            source = (at, tuple(shown), first, cut)
            key = f"{item.get('id')}:{index}"

            def record(scenario, out):
                for n, line, src in out:
                    state = "seen"
                    if not src[1][n - src[2]]:
                        state = "cut" if src[3] else "not passed on"
                    elif any(src[0] < c <= at for c in compactions):
                        state = "compacted"
                    if state != "seen":
                        # Another command may have shown the same lines since
                        since = max([c for c in compactions if c <= at], default=0)
                        near = [src[4].get(k) for k in (n - 1, n, n + 1)]
                        near = "\n".join(v for v in near if v is not None)
                        if any(since < c[1] <= began and near in c[2] for c in calls):
                            state = "seen another way"
                    skips.append((scenario, key, state, len(line.encode()) + 1, name, n))

            source = (*source, dict(enumerate(lines, first)))
            if notes:
                counts["real notes"] += len(notes)
                memory = real.get(name)
                for a, b in notes:
                    for n in range(a, b + 1):
                        old = memory.lines.get(n) if memory else None
                        if old:
                            record("real", [(n, *old)])
                        else:
                            skips.append(("real", key, "unknown", 0, name, n))
            now = int(at)
            if mode != "sed":
                memory = real.setdefault(name, Memory())
                for n, line in enumerate(lines, first):
                    if line is not None:
                        memory.lines[n] = (line, source)
                record("plain", plain.setdefault(name, Memory()).read(first, lines, now, mode == "plain", source))
                good = [n for n, ok in enumerate(shown, first) if ok]
                record("safe", safe.setdefault(name, Memory()).read(first, lines, now, mode == "plain", source, good))
            record("every", every.setdefault(name, Memory()).read(first, lines, now, True, source))
    return counts, skips


def report(files, examples):
    counts, seen, skips = collections.Counter(), set(), []
    with ProcessPoolExecutor(min(5, os.cpu_count() or 1)) as pool:
        for c, s in pool.map(replay, files, chunksize=4):
            counts += c
            fresh = {row[:2] for row in s} - seen  # a forked session repeats its parent
            skips += [row for row in s if row[:2] in fresh]
            seen |= fresh
    print(f"{len(files)} sessions, {counts['reads']:,} range reads placed "
          f"({counts['reads plain']:,} plain, {counts['reads raw']:,} --raw, {counts['reads sed']:,} sed -n), "
          f"{counts['reads not placed']:,} not placed")
    print(f"{counts['bytes'] // 4:,} tokens read; {counts['reads in a cut call']:,} reads were in a call Codex cut\n")
    names = {
        "real": "Notes trm really printed",
        "plain": "Today's rules, plain `trm read -r`",
        "every": "Today's rules, if every range read used them",
        "safe": "Plain reads, only lines the log confirms",
    }
    states = ["seen", "seen another way", "cut", "not passed on", "compacted", "unknown"]
    print(f"{'lines left out':46}{'reads':>6}{'lines':>8}{'~tokens':>9}" + "".join(f"{s:>18}" for s in states))
    for scenario, name in names.items():
        rows = [r for r in skips if r[0] == scenario]
        by = collections.Counter(r[2] for r in rows)
        print(f"{name:46}{len({r[1] for r in rows}):6}{len(rows):8}{sum(r[3] for r in rows) // 4:9}"
              + "".join(f"{by[s]:18}" for s in states))
    for scenario in names:
        rows = [r for r in skips if r[0] == scenario]
        known = [r for r in rows if r[2] != "unknown"]
        bad = [r for r in known if r[2] in ("cut", "not passed on", "compacted")]
        reads = {r[1] for r in known}
        print(f"\n{names[scenario]}: {len(bad)} of {len(known)} lines never reached the agent or were gone "
              f"({100 * len(bad) / max(1, len(known)):.1f}%), in {len({r[1] for r in bad})} of {len(reads)} reads", end="")
    print()
    if examples:
        groups = collections.defaultdict(list)
        for _, key, state, _, name, n in (r for r in skips if r[0] == "plain"):
            if state in ("cut", "not passed on", "compacted"):
                groups[key, state, name].append(n)
        random.seed(1)
        for (key, state, name), lines in random.sample(sorted(groups.items()), min(examples, len(groups))):
            print(f"  {state}: {name} lines {lines[0]}-{lines[-1]} ({len(lines)}), command {key}")


# --- Self-test --------------------------------------------------------------------------


def self_test(trm):
    # The rules must match the real trm: random reads, some of them --raw, and edits
    pick = random.Random(7)
    notes = 0
    with tempfile.TemporaryDirectory() as root:
        root = Path(root)
        (root / "config.toml").write_text("[read]\ndelta = true\ndelta_ranges = true\n")
        env = dict(os.environ, TRM_HOME=str(root), TRM_CONFIG=str(root / "config.toml"), TRM_NO_TELEMETRY="1")
        # Under Claude Code trm leaves nothing out, and this may run there
        for key in ("CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT", "CLAUDE_CODE_SESSION_ID", "CLAUDE_SESSION_ID"):
            env.pop(key, None)
        for session in range(40):
            env["TRM_SESSION"] = f"check-{session}"
            lines = [f"{n} " + "x" * pick.choice([0, 5, 40, 90]) for n in range(1, 301)]
            (root / "f.txt").write_text("\n".join(lines) + "\n")
            memory = Memory()
            for step in range(45 if session == 0 else 12):
                if pick.random() < 0.05:
                    lines[pick.randrange(300)] += " edited"
                    (root / "f.txt").write_text("\n".join(lines) + "\n")
                    memory = Memory()
                first = pick.randint(1, 290)
                last = min(300, first + pick.choice([0, 3, 20, 80]))
                raw = pick.random() < 0.2
                out = subprocess.run([trm, "read", "f.txt", "-r", f"{first}-{last}", *(["--raw"] if raw else [])],
                                     cwd=root, env=env, capture_output=True, text=True, check=True).stdout
                text = lines[first - 1 : last]
                skipped = {n for n, *_ in memory.read(first, text, 1000, not raw, None)}
                found = take(out.split("\n")[:-1], 0, first, last)
                real = {n for a, b in found[1] for n in range(a, b + 1)}
                assert skipped == real, (session, step, first, last, sorted(skipped ^ real)[:5])
                notes += len(found[1])
    assert notes > 50, notes

    # Finding each read's lines in the output of a command
    out = "a1\na2\n[trm: lines 3-4 unchanged; use -r 3-4 to reprint]\na5\n---\nb7\n"
    found, missed = printed_reads("cd /p && trm read a -r 1-5; echo ---; sed -n '7p' b", "/x", out)
    assert missed == 0 and [f[:3] for f in found] == [("plain", "/p/a", 1), ("sed", "/p/b", 7)], found
    assert found[0][3:] == (["a1", "a2", None, None, "a5"], [(3, 4)])
    assert printed_reads("rg x; trm read a -r 1-5", "/x", out) == ([], 1)
    assert printed_reads("trm read a -r 1-2", "/x", out) == ([], 1)
    assert printed_reads("trm read a -r 1-5 | wc -l", "/x", out) == ([], 0)

    # A script may trim the ends of what it passes on, and Codex may still cut the middle
    code = ["", "    a()", "    b()", "    c()", "    d()", "    e()", "}", ""]
    assert visible(code, "\n".join(code).strip()) == [True] * 8
    assert visible(code, "a()\n    b()\n  …9 tokens truncated…d()\n    e()\n}") == [True] * 3 + [False] * 2 + [True] * 3
    assert visible(["    a()"], "    b()") == [False]
    assert visible(code, "x\n" + "\n".join(code[:3]) + "\n  …9 tokens truncated…") == [True] * 3 + [False] * 5

    # A whole session: lines cut, not passed on, compacted, confirmed, and an edited file
    big = [f"line {n} of the sample file, long enough" for n in range(1, 101)]

    def session(after_first, visible_first, second="trm read f -r 41-80"):
        rows, clock = [], [1_800_000_000]

        def add(payload, wait=1):
            clock[0] += wait
            stamp = datetime.fromtimestamp(clock[0]).astimezone().isoformat()
            rows.append(json.dumps({"timestamp": stamp, "payload": payload}))

        def call(name, script, printed, got):
            add({"type": "custom_tool_call", "call_id": name})
            add({"type": "item_completed", "item": {"type": "CommandExecution", "id": name, "command": ["sh", "-c", script],
                 "cwd": "file:///p", "aggregated_output": printed, "duration": {"secs": 0, "nanos": 5}}})
            add({"type": "custom_tool_call_output", "call_id": name, "output": [{"type": "input_text", "text": got}]})

        one = "\n".join(big[:60]) + "\n"
        call("one", "trm read f -r 1-60", one, visible_first(one))
        for payload, wait in after_first:
            add(payload, wait)
        two = "\n".join(big[40:80]) + "\n"
        call("two", second, two, two)
        with tempfile.NamedTemporaryFile("w", suffix=".jsonl", delete=False) as file:
            file.write("\n".join(rows))
        try:
            skips = replay(file.name)[1]
        finally:
            os.unlink(file.name)
        return {s: dict(collections.Counter(r[2] for r in skips if r[0] == s)) for s in ("plain", "safe", "every")}

    whole = lambda text: text
    # Codex keeps the start and the end: here lines 1-20 and half of 21, then 51-60
    cut = lambda text: ("Warning: truncated output (original token count: 611)\n" + "\n".join(big[:20]) + "\nline 2"
                        "…300 tokens truncated…e file\n" + "\n".join(big[50:60]) + "\n")
    both = {"seen": 20}
    assert session([], whole) == {"plain": both, "safe": both, "every": both}
    assert session([], cut)["plain"] == {"cut": 10, "seen": 10}
    assert session([], cut)["safe"] == {"seen": 10}
    assert session([], lambda text: "exit 0")["plain"] == {"not passed on": 20}
    assert session([], lambda text: json.dumps({"output": text}))["plain"] == both
    compact = session([({"type": "compaction"}, 1)], whole)
    assert compact["plain"] == {"compacted": 20} and compact["safe"] == {}, compact
    assert session([({"type": "token_count"}, TTL + 5)], whole)["plain"] == {}
    edit = {"type": "item_completed", "item": {"type": "FileChange", "id": "e", "changes": {"/p/f": {"type": "update"}}}}
    assert session([(edit, 1)], whole)["plain"] == {}
    raw = session([], whole, "trm read f -r 41-80 --raw")
    assert raw["plain"] == {} and raw["every"] == both, raw
    print(f"self-test passed ({notes} notes compared with {trm})")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--days", type=float, default=14)
    parser.add_argument("--sessions", type=Path, default=Path.home() / ".codex/sessions")
    parser.add_argument("--examples", type=int, default=0)
    parser.add_argument("--self-test", metavar="TRM", help="check this script against a trm binary")
    options = parser.parse_args()
    if options.self_test:
        self_test(options.self_test)
    else:
        since = time.time() - options.days * 86400
        report([p for p in sorted(options.sessions.rglob("*.jsonl")) if p.stat().st_mtime > since], options.examples)
