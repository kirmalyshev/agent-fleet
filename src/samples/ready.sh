#!/bin/sh
# agent-fleet:sample - delete this line once the script is filled in; until then the fleet does not use it
#
# The fleet runs this in a NEW worktree, before the agent starts. $1 is the worktree.
# It runs only as committed on the default branch. A non-zero exit fails the spawn.
# Keep it quick (15 minutes at most): services start when an agent needs them.
# It must touch nothing outside $1 and what belongs to this worktree alone.
set -eu
cd "$1"

# Dependencies:
#   npm ci
#   uv sync
# Settings the checkout does not hold:
#   cp ../main-checkout/.env .env
# This worktree's own slot (database name, ports), from the repository's own command:
#   ./dev db setup
