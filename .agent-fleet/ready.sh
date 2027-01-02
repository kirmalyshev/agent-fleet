#!/bin/sh
# usage: ready.sh <worktree-path>
# This repository's ready hook: the fleet runs it in each new worktree, as committed on the
# default branch, when its fleet.toml names no `ready` (docs/PROTOCOL.md).
#
# Each worktree builds into its own target/, which retire removes with the tree: a target dir
# shared by worktrees ran one tree's test binary in another and reported its green (#590).
# `target-dir = "target"` (relative to the tree) beats a shared one in ~/.cargo/config.toml;
# only CARGO_TARGET_DIR in the agent's environment would still override it. Kept small: no
# incremental cache, line tables for this crate only, no debug info for third-party crates (#1829:
# about a fifth of a tree; a backtrace still names their functions, without file and line). At most 4 compile jobs per tree: several agents build at
# once on one machine, and uncapped each takes every core (16 Dec: load 275 on 12 cores).
# CARGO_BUILD_JOBS in the agent's environment still overrides it.
# What cargo runs here reads tests/no-upkeep.gitconfig as git's system settings (#2306), so the
# tests' clones start no upkeep nobody waits for. cargo makes the path absolute.
set -e
W=$(cd "$1" && pwd -P)
mkdir -p "$W/.cargo"
printf '[build]\ntarget-dir = "target"\nincremental = false\njobs = 4\n\n[profile.dev]\ndebug = "line-tables-only"\n\n[profile.dev.package."*"]\ndebug = false\n\n[profile.test]\ndebug = "line-tables-only"\n\n[profile.test.package."*"]\ndebug = false\n\n[env]\nGIT_CONFIG_SYSTEM = { value = "tests/no-upkeep.gitconfig", relative = true }\n' > "$W/.cargo/config.toml"
CD=$(cd "$W" && cd "$(git rev-parse --git-common-dir)" && pwd -P)
mkdir -p "$CD/info"
EX="$CD/info/exclude"
if ! grep -qxF '.cargo/' "$EX" 2>/dev/null; then
    [ -s "$EX" ] && [ -n "$(tail -c 1 "$EX")" ] && echo >> "$EX"
    echo '.cargo/' >> "$EX"
fi
echo "ready: cargo target/ in this tree, incremental off, line tables for this crate only"
