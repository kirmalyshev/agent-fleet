#!/bin/sh
# agent-fleet:sample - delete this line once the script is filled in; until then the fleet does not use it
#
# The fleet runs this to retire a worktree, in the main checkout. $1 is the worktree;
# $2 is --decide=delete when its uncommitted changes were accepted for deletion.
# It runs only as committed on the default branch. Exit 0: the worktree is gone.
# Any other exit: refused, and what you print says why.
#
# The fleet has already refused uncommitted work, unpushed work in a repository inside the
# tree, commits on no branch and a locked worktree. This script must see to the rest:
# refuse a tree somebody is working in, stop only the processes it started, and delete
# only the data of THIS worktree.
set -eu
tree=$1

# 1. Stop this worktree's services:
#   (cd "$tree" && ./dev down)
#   docker compose -p "$(basename "$tree")" down --volumes
# 2. Drop its database and free its slot:
#   (cd "$tree" && ./dev db drop)
# 3. Remove the worktree (without this line the tree stays):
#   if [ "${2:-}" = --decide=delete ]; then git worktree remove --force "$tree"
#   else git worktree remove "$tree"; fi
