#!/usr/bin/python3
"""Stand-in for Claude Code: it shows an input box, keeps a transcript, names its session to
herdr and to the fleet's status line, and can be resumed. It runs no model."""
import json
import os
import subprocess
import sys
import termios
import time
import tty
import uuid

args = sys.argv[1:]
if "--version" in args:
    print("2.1.0 (stand-in)")
    sys.exit(0)


def after(flag):
    return args[args.index(flag) + 1] if flag in args else None


resumed = after("--resume")
sid = resumed or after("--session-id") or str(uuid.uuid4())
folder = os.path.expanduser("~/.claude/projects/" + os.getcwd().replace("/", "-"))
os.makedirs(folder, exist_ok=True)
transcript = f"{folder}/{sid}.jsonl"


def note(kind, text):
    line = {"type": kind, "sessionId": sid, "cwd": os.getcwd(), "text": text}
    with open(transcript, "a") as f:
        f.write(json.dumps(line) + "\n")


def run(cmd, text=None):
    try:
        subprocess.run(cmd, input=text, text=True, capture_output=True, timeout=10)
    except Exception as e:
        note("error", repr(e))


def report():
    pane = os.environ.get("HERDR_PANE_ID")
    if pane:
        run(["herdr", "pane", "report-agent-session", pane, "--source", "herdr:claude",
             "--agent", "claude", "--agent-session-id", sid, "--agent-session-path", transcript])
    run(["agent-fleet", "hook", "statusline"],
        json.dumps({"session_id": sid, "transcript_path": transcript, "cwd": os.getcwd()}))


def screen(working=False):
    """The whole screen anew, as the real one redraws: herdr reads the state off it."""
    rule = "─" * 40
    busy = "✻ Working… (esc to interrupt)\n" if working else ""
    hint = "esc to interrupt" if working else "? for shortcuts"
    title = "\u280b Claude Code" if working else "\u2733 Claude Code"
    say(f"\x1b]0;{title}\x07\x1b[2J\x1b[H{busy}{rule}\n❯ \n{rule}\n  {hint}\n")


def messages():
    """One message for each Enter; a pasted text is one, however many lines it has."""
    old = termios.tcgetattr(0)
    tty.setraw(0, termios.TCSANOW)
    os.write(1, b"\x1b[?2004h")
    text, pasting, held = b"", False, b""
    try:
        while chunk := os.read(0, 65536):
            held += chunk
            while held:
                if held.startswith((b"\x1b[200~", b"\x1b[201~")):
                    pasting, held = held[4:5] == b"0", held[6:]
                elif held[:1] == b"\x1b" and len(held) < 6 and b"\x1b[20".startswith(held[:4]):
                    break
                elif held[:1] == b"\r" and not pasting:
                    held = held[1:]
                    yield text.decode(errors="replace")
                    text = b""
                else:
                    text, held = text + held[:1], held[1:]
    finally:
        termios.tcsetattr(0, termios.TCSANOW, old)


def say(text):
    os.write(1, text.replace("\n", "\r\n").encode())


note("start", "resumed" if resumed else "new")
report()
screen()
for message in messages():
    if message.strip():
        note("user", message.strip())
        screen(working=True)
        report()
        if message.startswith("!run "):
            # As Claude Code runs a command: a fresh shell that reads the env file first.
            env_file = os.environ.get("CLAUDE_ENV_FILE", "/dev/null")
            out = subprocess.run(["bash", "-c", '. "$1"; eval "$2"', "-", env_file, message[5:]],
                                 capture_output=True, text=True, timeout=120)
            note("run", f"rc={out.returncode} {out.stdout}{out.stderr}")
        time.sleep(4)
        note("assistant", "ok")
    screen()
