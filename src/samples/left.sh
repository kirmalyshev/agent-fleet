#!/bin/sh
# agent-fleet:sample - delete this line once the script is filled in; until then the fleet does not use it
#
# Lists what stayed behind: one line for each thing that belongs to NO existing worktree,
# as "<bytes or -> <name>". Print nothing when nothing is left. It deletes nothing.
set -eu

# From the repository's own command, for example the slots whose worktree is gone:
#   ./dev ls | awk '/no worktree/ { print "-", $1 }'
# Databases named for a worktree (compare with `git worktree list`):
#   psql -Atc "select '- ' || datname from pg_database where datname like 'myapp\_%'"
