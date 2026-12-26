#!/bin/sh
# agent-fleet:accepted #2001
# The fleet runs this in the main checkout, daily and when the disk is short, while agents work.
# Retire removes a worktree with its build output, and the sweep removes a finished one after
# 3 days idle. Until then it keeps its target/ and web/node_modules: this removes those, and
# nothing else, from a linked worktree that is unlocked, clean, with every commit on a remote and
# no process in it. The main checkout and the merge gate's two warm trees keep theirs.
set -eu

command -v lsof >/dev/null || { echo "clean: no lsof, cannot tell which trees are in use: nothing removed"; exit 0; }
here=$(pwd -P)
# Every open file and working directory, and every command line. lsof exits 1 on any file it
# cannot read, so its proof is that it saw this shell's own directory.
open=$(lsof -w -nP -Fn 2>/dev/null) || true
printf '%s\n' "$open" | grep -qxF "n$here" || { echo "clean: lsof cannot see this shell: nothing removed" >&2; exit 1; }
cmds=$(ps -Aww -o command=)

in_use() {
    printf '%s\n' "$open" | P="n$1" awk '$0 == ENVIRON["P"] || index($0, ENVIRON["P"] "/") == 1 { f = 1 } END { exit !f }' ||
        printf '%s\n' "$cmds" | grep -qF -- "$1/"
}

# "<path>" of each linked, unlocked worktree: the first block is the main checkout.
trees=$(git worktree list --porcelain | awk '
    /^worktree / { p = substr($0, 10); n++; locked = 0 }
    /^locked/ { locked = 1 }
    /^$/ { if (n > 1 && !locked) print p }')

printf '%s\n' "$trees" | while IFS= read -r tree; do
    [ -n "$tree" ] && [ -d "$tree" ] || continue
    tree=$(cd "$tree" && pwd -P)
    [ "$tree" != "$here" ] || continue
    case ${tree##*/} in merge-gate.result | merge-gate.replay) continue ;; esac
    found=
    for d in target web/node_modules desktop/target; do
        [ -d "$tree/$d" ] && [ ! -L "$tree/$d" ] && git -C "$tree" check-ignore -q "$d" && found="$found $d"
    done
    [ -n "$found" ] || continue
    if ! dirty=$(git -C "$tree" --no-optional-locks status --porcelain --untracked-files=normal) || [ -n "$dirty" ]; then
        echo "clean: kept $tree: uncommitted work"
    elif ! ahead=$(git -C "$tree" rev-list -n 1 HEAD --not --remotes) || [ -n "$ahead" ]; then
        echo "clean: kept $tree: commits on no remote"
    elif in_use "$tree"; then
        echo "clean: kept $tree: in use"
    else
        for d in $found; do
            kb=$(du -sk "$tree/$d" | cut -f1)
            rm -rf "${tree:?}/$d"
            echo "clean: removed $tree/$d ($((kb / 1024)) MB)"
        done
    fi
done
