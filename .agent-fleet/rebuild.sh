#!/bin/sh
# The files a tool builds and the repository commits, and how to build them (#1459). Two PRs
# that change `web/` always conflict in them, so `agent-fleet merge` rebuilds them itself. It
# runs the base branch's copy of this file with `sh`: `--list` prints the built paths, one per
# line; without it, it builds them in the current directory, a scratch worktree of the merge.
set -eu

if [ "${1:-}" = --list ]; then
    printf '%s\n' \
        src/board-next.html src/board-term.js src/board-next.licenses.md \
        web/src/theme/fleet.css web/src/theme/fleet.js
    exit 0
fi
cd web
bun install --frozen-lockfile
bun run build
