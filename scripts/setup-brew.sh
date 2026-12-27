#!/bin/sh
# The whole way of a new person (#1899): `brew install` of this commit's formula, then
# `agent-fleet setup` on a clean HOME (scripts/setup-e2e.sh). Needs Homebrew; it installs
# agent-fleet and what the formula depends on, so run it on a machine made for it.
# Usage: scripts/setup-brew.sh <this commit's agent-fleet for this system>
set -eu
[ $# -eq 1 ] || { echo "usage: $0 <agent-fleet>" >&2; exit 2; }
here=$(cd "$(dirname "$0")" && pwd)
d=$(mktemp -d)
# Both names the formula has: it is read for every system, installed for this one.
cp "$1" "$d/agent-fleet-x86_64-unknown-linux-gnu"
cp "$1" "$d/agent-fleet-aarch64-apple-darwin"
(cd "$d" && shasum -a 256 agent-fleet-* >SHA256SUMS)
# A build that is no release says `X.Y.Z+main`; the formula and its test take that as the version.
version=$("$1" --version | awk '{print $2}')
brew tap-new --no-git local/fleet
"$here/homebrew-formula.sh" "$version" "$d/SHA256SUMS" "file://$d" \
  >"$(brew --repository local/fleet)/Formula/agent-fleet.rb"
# A Homebrew too old to have `trust` asks for none.
if brew commands | grep -qx trust; then brew trust --formula local/fleet/agent-fleet; fi
start=$(date +%s)
brew install local/fleet/agent-fleet
echo "setup-brew: brew install took $(($(date +%s) - start)) s"
"$here/setup-e2e.sh" "$(brew --prefix)/bin/agent-fleet"
echo "setup-brew: from brew install to every step ticked and taken away: $(($(date +%s) - start)) s"
