#!/bin/sh
# Whether a PR's diff needs the macOS build (#1433). Reads the changed paths on stdin, one per
# line, and prints `false` when every one is listed here as unable to change the macOS result,
# else `true`. A path not listed runs it, and so does an empty diff.
#
# A listed file may be read by a test only if the test says the same on Linux, which runs it.
set -eu
needed=false
seen=false
while IFS= read -r path || [ -n "$path" ]; do
  [ -n "$path" ] || continue
  seen=true
  case $path in
    # `agent-fleet init` writes it, compiled into the binary.
    docs/brief.example.md) needed=true ;;
    web/* | src/board-next.html | src/board-next.licenses.md) ;;
    docs/*.md | docs/images/*) ;;
    README.md | CONTRIBUTING.md | SECURITY.md | AGENTS.md | CLAUDE.md | LICENSE) ;;
    *) needed=true ;;
  esac
done
[ "$seen" = true ] || needed=true
echo "$needed"
