#!/bin/sh
# Builds the board page for a program that ships (#2006), with the Bun web/package.json pins.
# From npm, whose versions cannot be moved, and with no action: the jobs that hand out a program
# run none but GitHub's own.
set -eu
cd "$(dirname "$0")/../web"
want=$(sed -n 's/.*"packageManager": "bun@\([^"]*\)".*/\1/p' package.json)
[ "$(bun --version 2>/dev/null)" = "$want" ] || npm install -g "bun@$want"
bun install --frozen-lockfile
bun run build
