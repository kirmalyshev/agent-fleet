#!/bin/sh
# agent-fleet:accepted #1459
# The files a tool builds and the repository commits, and how to build them (#1459). Two PRs
# that change `web/` always conflict in them, so `agent-fleet merge` rebuilds them itself. It
# runs the base branch's copy of this file with `sh`: `--list` prints the built paths, one per
# line; without it, it builds them in the current directory, a scratch worktree of the merge.
# needs-bun: web/package.json
set -eu

if [ "${1:-}" = --list ]; then
    printf '%s\n' \
        src/board-next.html src/board-csp.txt src/board-next.licenses.md \
        src/board-app/main.js src/board-app/tabs.js src/board-app/term.js src/board-app/lazy.js src/board-app/rolldown-runtime.js \
        src/board-font-figtree.woff2 src/board-font-mono.woff2 src/board-font-mono-cyrillic.woff2 \
        web/src/theme/fleet.css web/src/theme/fleet.js
    exit 0
fi
cd web
# Another Bun may print another page, so only the pinned one builds (#1989): the PATH's own, else
# the one where Bun's installer puts it, which a host service that merges has not on its PATH. Its
# directory goes in front, for the `bun` the build's own scripts call.
want=$(sed -n 's/.*"packageManager": "bun@\([^"]*\)".*/\1/p' package.json)
have=$(bun --version 2>/dev/null) || have=
if [ "$have" != "$want" ]; then
    dir=${BUN_INSTALL:-$HOME/.bun}/bin
    installed=$("$dir/bun" --version 2>/dev/null) || installed=
    if [ "$installed" != "$want" ]; then
        echo "rebuild.sh needs Bun $want, found ${have:-none} on PATH and ${installed:-none} in $dir; install it: curl -fsSL https://bun.sh/install | bash -s bun-v$want" >&2
        exit 1
    fi
    PATH="$dir:$PATH"
fi
bun install --frozen-lockfile
bun run build
