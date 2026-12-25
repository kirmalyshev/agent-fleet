#!/bin/sh
# The files a tool builds and the repository commits, and how to build them (#1459). Two PRs
# that change `web/` always conflict in them, so `agent-fleet merge` rebuilds them itself. It
# runs the base branch's copy of this file with `sh`: `--list` prints the built paths, one per
# line; without it, it builds them in the current directory, a scratch worktree of the merge.
# needs-bun: web/package.json
set -eu

if [ "${1:-}" = --list ]; then
    printf '%s\n' \
        src/board-next.html src/board-term.js src/board-next.licenses.md \
        web/src/theme/fleet.css web/src/theme/fleet.js
    exit 0
fi
cd web
# Where Bun's installer puts it: a host service that merges has a PATH without it. After the
# PATH's own, so that a Bun found there wins.
PATH="$PATH:${BUN_INSTALL:-$HOME/.bun}/bin"
# Another Bun may print another page, so only the pinned one builds (#1989).
want=$(sed -n 's/.*"packageManager": "bun@\([^"]*\)".*/\1/p' package.json)
have=$(bun --version 2>/dev/null) || have=
if [ "$have" != "$want" ]; then
    echo "rebuild.sh needs Bun $want, found ${have:-none}; install it: curl -fsSL https://bun.sh/install | bash -s bun-v$want" >&2
    exit 1
fi
bun install --frozen-lockfile
bun run build
