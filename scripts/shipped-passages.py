#!/usr/bin/env python3
"""Every passage of brief.md and coordinator.md that was ever shipped, as docs/shipped/*.passages.

`agent-fleet rules` tells by them which part of an edited copy is the program's (#2823). Made once,
in a clone that still has every version, and committed: neither the program nor a test needs the
branches. Beside each hash stands the first version that had it, counted from 1 in the history. A version counts only when its bytes have a hash of docs/shipped/*.history. Later texts
add their passages by `AGENT_FLEET_SHIPPED_APPEND=1 cargo test shipped`; no line is ever taken out.
Usage: scripts/shipped-passages.py, in the clone's root.
"""
import re
import subprocess

TEXTS = {"brief.md": "docs/brief.example.md", "coordinator.md": "agents/coordinator.md"}


def git(*args):
    return subprocess.run(["git", *args], capture_output=True, check=True).stdout


def fnv1a(data):
    h = 0xCBF29CE484222325
    for byte in data:
        h = ((h ^ byte) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return f"{h:016x}"


def blocks(text):
    """As `shipped::parts` cuts it."""
    out, words = [], []
    for line in (line.strip() for line in text.split("\n")):
        heading = line.startswith("#")
        if not line or heading or re.match(r"(- |\* |[0-9]+\. )", line):
            out.append(words)
            words = []
        words = words + line.split()
        if heading:
            out.append(words)
            words = []
    return [" ".join(words) for words in out + [words] if words]


for name, path in TEXTS.items():
    wanted = open(f"docs/shipped/{name}.history").read().split()
    found = {}
    for where in (["origin/main"], ["--all"]):
        for commit in git("log", *where, "--full-history", "--format=%H", "--", path).decode().split():
            try:
                body = git("show", f"{commit}:{path}")
            except subprocess.CalledProcessError:
                continue  # the commit that took the file away
            digest = fnv1a(body)
            if digest in wanted and digest not in found:
                found[digest] = body
                print(f"{name} {digest}: {commit[:12]} ({where[0]})")
    for digest in wanted:
        if digest not in found:
            print(f"{name} {digest}: NOT FOUND, its passages count as the person's")
    passages = {}
    for at, digest in enumerate(wanted, 1):
        for b in blocks(found.get(digest, b"").decode()):
            passages.setdefault(fnv1a(b.encode()), at)
    out = f"docs/shipped/{name}.passages"
    try:
        for line in open(out):
            passages.setdefault(line.split()[0], int(line.split()[1]))
    except FileNotFoundError:
        pass
    with open(out, "w") as f:
        f.writelines(f"{p} {at}\n" for p, at in sorted(passages.items()))
    print(f"{out}: {len(passages)} passages of {len(found)} of {len(wanted)} versions")
