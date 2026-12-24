#!/usr/bin/env python3
"""Whether the lines a PR changes in one .rs file take the macOS build (#1563).

Usage: ci-macos-lines.py BASE HEAD PATH, from the checkout's root. Prints `true` or `false`.
scripts/ci-macos-needed.sh asks this for the files it does not list by name; it reads `false` as
the only answer that skips, so a failure here takes the build.

An added or removed line counts when it, a function around it, or a `cfg` around it says so, each
read from the side of the diff the line is on. Test modules and `//` lines do not count.
"""
import re
import subprocess
import sys

CALLS = re.compile(
    r'remove_dir|remove_file|libc::kill|killpg|\.kill\(\)|start_kill|"worktree",\s*"remove"'
)
# A `cfg` attribute Linux does not compile; a `cfg!` branch compiles everywhere.
MAC = re.compile(
    r'target_os\s*=\s*"macos"|not\(\s*target_os\s*=\s*"linux"\s*\)|target_vendor\s*=\s*"apple"'
)
LITERAL = re.compile(
    r"""
    (?P<line>//[^\n]*)
  | (?P<block>/\*)
  | (?P<raw>\b[bc]?r(?P<hashes>\#*)"(?:.|\n)*?"(?P=hashes))
  | (?P<string>"(?:\\(?:.|\n)|[^"\\])*")
  | (?P<char>'(?:\\[^\n']+|\\'|[^\\'\n])')
  | (?P<open>\b[bc]?r\#*"|")
    """,
    re.VERBOSE,
)


class Unreadable(Exception):
    pass


def spaces(text):
    return re.sub(r"[^\n]", " ", text)


def strip(text):
    """`text` without its comments, and again without its literals too; both as long as `text`."""
    code, bare, at = [], [], 0
    while m := LITERAL.search(text, at):
        end = m.end()
        if m["open"]:
            raise Unreadable("a string does not end")
        if m["block"]:
            depth = 1
            while depth:
                n = re.compile(r"/\*|\*/").search(text, end)
                if not n:
                    raise Unreadable("a comment does not end")
                depth += 1 if n[0] == "/*" else -1
                end = n.end()
        piece = text[m.start() : end]
        comment = m["line"] is not None or m["block"] is not None
        code += [text[at : m.start()], spaces(piece) if comment else piece]
        bare += [text[at : m.start()], spaces(piece)]
        at = end
    return "".join(code) + text[at:], "".join(bare) + text[at:]


class Source:
    def __init__(self, text):
        self.lines = text.split("\n")
        self.code, self.bare = strip(text)
        self.pairs = {}
        stack = []
        for i, c in enumerate(self.bare):
            if c in "([{":
                stack.append(i)
            elif c in ")]}":
                if not stack or "([{".index(self.bare[stack[-1]]) != ")]}".index(c):
                    raise Unreadable("the brackets do not match")
                self.pairs[stack.pop()] = i
        if stack:
            raise Unreadable("a bracket is not closed")

    def line(self, at):
        return self.bare.count("\n", 0, at) + 1

    def end_of(self, at):
        """Where what an attribute at `at` applies to ends."""
        space = re.compile(r"\s*")
        at = space.match(self.bare, at).end()
        while self.bare.startswith("#[", at):
            at = space.match(self.bare, self.pairs[at + 1] + 1).end()
        head = re.compile(
            r'(?:(?:pub(?:\s*\([^)]*\))?|async|unsafe|default|extern(?:\s*"[^"]*")?'
            r"|const(?=\s+(?:unsafe\s+)?fn\b))\s+)*(\w*)"
        ).match(self.code, at)[1]
        item = head in ("fn", "mod", "impl", "struct", "enum", "trait", "union", "macro_rules")
        statement = head in ("let", "use", "static", "const", "type")
        while at < len(self.bare):
            c = self.bare[at]
            if c in ")]}":
                return at - 1
            if c == ";" or (c == "," and not item and not statement):
                return at
            if c in "([{":
                at = self.pairs[at]
                if c == "{" and not statement:
                    more = re.compile(r"\s*(else\b|=>|\.|\?)").match(self.bare, at + 1)
                    if item or not more:
                        return at
            at += 1
        return at - 1

    def attributes(self):
        """(start, its text, the end of what it applies to), in lines."""
        for m in re.finditer(r"#(!?)\[", self.bare):
            close = self.pairs[m.end() - 1]
            text = self.code[m.start() : close + 1]
            if m[1]:
                around = [(o, c) for o, c in self.pairs.items() if o < m.start() < c]
                o, c = max(around, default=(0, len(self.bare)))
                yield self.line(o), text, self.line(c)
            else:
                yield self.line(m.start()), text, self.line(self.end_of(close + 1))

    def functions(self):
        """(first line, last line) of every function, with the attributes above it."""
        for m in re.finditer(r"\bfn\s+(?:r#)?\w", self.bare):
            first = self.line(m.start())
            while first > 1 and self.lines[first - 2].strip().startswith(("#", "//", ")]")):
                first -= 1
            yield first, self.line(self.end_of(m.start()))


def counted(text, changed, test_file):
    """Whether one of the `changed` lines (from 1) of `text` takes the build."""
    source = Source(text)
    test, mac = set(), set()
    for first, attribute, last in source.attributes():
        span = range(first, last + 1)
        if re.match(r"#\[\s*cfg(_attr)?\b|#!\[\s*cfg(_attr)?\b", attribute) and MAC.search(attribute):
            mac.update(span)
        under = "\n".join(source.code.split("\n")[first - 1 : last])
        if attribute == "#[cfg(test)]" and re.search(r"\]\s*(pub(\(crate\))?\s+)?mod\b", under):
            test.update(span)
    code = source.code.split("\n")
    acts = set()
    if not test_file:
        for first, last in source.functions():
            body = [code[n - 1] for n in range(first, last + 1) if n not in test]
            if CALLS.search("\n".join(body)):
                acts.update(range(first, last + 1))
    for n in changed:
        line = source.lines[n - 1].strip()
        if not line or line.startswith("//") or n in test:
            continue
        # A `/*` or `*/` takes code out, or brings it back, on lines the diff does not show.
        if any(mark in line and mark not in code[n - 1] for mark in ("/*", "*/")):
            return True
        if n in mac or n in acts or (not test_file and CALLS.search(code[n - 1])):
            return True
    return False


def git(*args):
    return subprocess.run(["git", *args], check=True, capture_output=True).stdout.decode()


def needed(base, head, path):
    test_file = bool(re.search(r"(^|/)tests/|/tests\.rs$", path))
    old, new = [], []
    diff = git("diff", "--no-color", "--no-ext-diff", "--no-renames", "--unified=0", base, head, "--", path)
    for m in re.finditer(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@", diff, re.M):
        for side, start, count in ((old, m[1], m[2]), (new, m[3], m[4])):
            side.extend(range(int(start), int(start) + int(1 if count is None else count)))
    if not old and not new:
        raise Unreadable("no changed line")
    if re.search(r"^deleted file mode", diff, re.M):
        raise Unreadable("the file is deleted or renamed")
    added = re.search(r"^new file mode", diff, re.M)
    if not added and counted(git("show", f"{base}:{path}"), old, test_file):
        return True
    return counted(git("show", f"{head}:{path}"), new, test_file)


if __name__ == "__main__":
    try:
        print("true" if needed(*sys.argv[1:4]) else "false")
    except (Unreadable, subprocess.CalledProcessError, UnicodeDecodeError) as error:
        print(f"{sys.argv[3]}: {error}", file=sys.stderr)
        print("true")
