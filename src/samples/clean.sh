#!/bin/sh
# agent-fleet:sample - delete this line once the script is filled in; until then the fleet does not use it
#
# The fleet runs this in the main checkout, when the disk is short, while agents work.
# It runs only as committed on the default branch, 15 minutes at most. A non-zero exit is
# reported.
#
# It must refuse a worktree somebody is in, uncommitted work and unpushed work, and it
# asks nothing. Delete only what is provably this repository's and belongs to no worktree
# in use: never by a name that only looks alike.
set -eu

# The repository's own command:
#   ./dev clean
# Containers and volumes of a worktree that is gone. The name alone does not say so: a folder in
# another clone can have the same one. The label com.docker.compose.project.working_dir does:
#   docker compose -p <project whose containers all name a folder that is gone> down --volumes
# Dependency folders of finished worktrees (node_modules, venv) rebuild on demand.
