#!/usr/bin/env python3
"""Does this agent-fleet know every `agent-fleet` command in docs/START.md? (#2221)

    scripts/start-commands.py <program> [file]

The commands are those the text itself holds, in code blocks and inline code. Their subcommands
and flags are looked up in the program's `--help`, in an empty home: nothing else runs. A command that only a newer release
knows, in a text written for both ("if your version has ..."), takes the mark
`<!-- needs agent-fleet X.Y.Z -->` on the line above it or above its code block: an older
program is then not asked about it.
"""

import functools
import re
import shlex
import subprocess
import sys
import tempfile

MARK = re.compile(r"<!--\s*needs agent-fleet (\d+\.\d+\.\d+)\s*-->")
INLINE = re.compile(r"`([^`]+)`")


def version(text):
    return tuple(int(n) for n in text.split("."))


def code_of(text):
    """(line number, code, the version a mark asks for or None) of every piece of code."""
    fenced, needs, held, start = False, None, "", 0
    for number, line in enumerate(text.splitlines(), 1):
        if line.lstrip().startswith("```"):
            fenced = not fenced
            if not fenced:
                needs = None
            continue
        mark = MARK.search(line)
        if mark and not fenced:
            needs = version(mark[1])
            continue
        if fenced:
            start = start if held else number
            if line.endswith("\\"):
                held += line[:-1] + " "
                continue
            yield start, held + line, needs
            held = ""
        elif line.strip():
            for found in INLINE.finditer(line):
                yield number, found[1], needs
            needs = None


def commands(code):
    """The argument lists of the `agent-fleet` commands in one line of shell."""
    # A `<name>` is filled in before the shell's `<` could take it: in capitals, which is never
    # read as a subcommand.
    code = re.sub(r"<[^<>]*>", "X", code)
    lexer = shlex.shlex(code, posix=True, punctuation_chars=True)
    lexer.whitespace_split = True
    lexer.commenters = ""
    try:
        tokens = list(lexer)
    except ValueError:
        tokens = code.split()
    words = []
    for token in tokens + [";"]:
        comment = token.startswith("#")
        if not comment and not (token and set(token) <= set("();<>|&")):
            words.append(token)
            continue
        while words and re.match(r"[A-Z_][A-Z0-9_]*=", words[0]):
            words.pop(0)
        if words and re.fullmatch(r"(\S*bin/)?agent-fleet", words[0]):
            yield words[1:]
        else:
            # A command handed on as one string: `ssh host "agent-fleet ps"`.
            for word in words:
                if " " in word and "agent-fleet" in word:
                    yield from commands(word)
        words = []
        if comment:
            break


def unknown(help_of, args):
    """What the program does not know in `args`, or None. Only `<subcommands> --help` is run:
    an argument of the text passed on could run the command (`tell` takes `--help` as text)."""
    path, words = [], iter(args)
    for word in words:
        if word == "--":
            break
        answer = help_of(path)
        if word.startswith("-"):
            name, equals, _ = word.partition("=")
            # `      --port <PORT>` or `  -V, --version`.
            option = re.search(rf"^ +(?:-\w, )?{re.escape(name)}(?![\w-])( <| \[<)?", answer, re.M)
            if not option:
                return f"no flag `{name}`" + (f" of `{' '.join(path)}`" if path else "")
            if option[1] and not equals:
                next(words, None)
            continue
        listed = answer.partition("\nCommands:\n")[2].partition("\n\n")[0]
        # A word where a command has subcommands must be one of them.
        if listed and re.fullmatch(r"[a-z][a-z-]*", word):
            if word not in re.findall(r"^  (\S+)", listed, re.M):
                return f"no subcommand `{word}`"
            path.append(word)
    return None


def main(program, file="docs/START.md"):
    with open(file, encoding="utf-8") as text:
        pieces = list(code_of(text.read()))
    bad, asked = [], 0
    with tempfile.TemporaryDirectory() as home:

        def run(*words):
            return subprocess.run(
                [program, *words],
                env={"HOME": home, "PATH": "/usr/bin:/bin"},
                cwd=home,
                capture_output=True,
                text=True,
                check=True,
                timeout=30,
            ).stdout

        help_of = functools.cache(lambda path: run(*path, "--help"))
        have = re.search(r"\d+\.\d+\.\d+", run("--version"))[0]
        for line, code, needs in pieces:
            for args in commands(code):
                if needs and version(have) < needs:
                    continue
                asked += 1
                why = unknown(lambda path: help_of(tuple(path)), args)
                if why:
                    bad.append(f"{file}:{line}: agent-fleet {shlex.join(args)}: {why} in {have}")
    for line in bad:
        print(line)
    # A change of the text's form must not turn this into a check of nothing.
    if not asked:
        sys.exit(f"{file}: no agent-fleet command found")
    print(f"{asked} commands of {file} asked of {have}, {len(bad)} unknown")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main(*sys.argv[1:])
