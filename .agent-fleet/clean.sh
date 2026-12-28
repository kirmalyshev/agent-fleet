#!/bin/sh
# agent-fleet:accepted #2001
# The fleet runs this in the main checkout, daily and when the disk is short, while agents work.
# Retire removes a worktree with its build output, and the sweep removes a finished one after
# 3 days idle. Until then it keeps its target/ and web/node_modules: this removes those, and
# nothing else, from a linked worktree that is unlocked, clean, with every commit on a remote and
# no process in it. The merge gate's two warm trees keep theirs. The main checkout loses only a
# target/debug nothing wrote into for 7 days: the fleet's own program runs from target/release.
# Of what left.sh lists, a folder of empty folders goes too, a day after its last change.
set -eu

command -v lsof >/dev/null || { echo "clean: no lsof, cannot tell which trees are in use: nothing removed"; exit 0; }
here=$(pwd -P)

# Whether a process is in $1, read anew each time: a build may start while this runs (#2005).
# Every open file and working directory, and every command line. lsof exits 1 on any file it
# cannot read, so its proof is that it saw this shell's own directory. It may print a path that is
# not plain ASCII escaped, which matches nothing here: such a path counts as in use.
in_use() {
    [ -z "$(printf %s "$1" | LC_ALL=C tr -d '\040-\133\135-\176')" ] || return 0
    open=$(lsof -w -nP -Fn 2>/dev/null) || true
    printf '%s\n' "$open" | grep -qxF "n$here" || { echo "clean: lsof cannot see this shell: nothing more removed" >&2; exit 1; }
    cmds=$(ps -Aww -o command=)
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
    else
        # Sizes first: they take time, and the look at the processes comes right before the removal.
        sizes=$(for d in $found; do du -sk "$tree/$d"; done | awk '{ kb += $1 } END { print int(kb / 1024) }')
        if in_use "$tree"; then
            echo "clean: kept $tree: in use"
        else
            for d in $found; do rm -rf "${tree:?}/$d"; done
            echo "clean: removed$found from $tree ($sizes MB)"
        fi
    fi
done

d=target/debug
if [ -d "$d" ] && [ ! -L target ] && [ ! -L "$d" ] && git check-ignore -q "$d" &&
    recent=$(find "$d" -mtime -7 -print) && [ -z "$recent" ]; then
    kb=$(du -sk "$d" | cut -f1)
    if in_use "$here/$d"; then
        echo "clean: kept $here/$d: in use"
    else
        rm -rf "${here:?}/$d"
        echo "clean: removed $here/$d ($((kb / 1024)) MB)"
    fi
fi

# rmdir alone, so a file that appears meanwhile keeps its folder.
"${0%/*}/left.sh" | while read -r _ dir; do
    if held=$(find "$dir" \( ! -type d -o -mtime -1 \) -print) && [ -z "$held" ] && ! in_use "$dir"; then
        find "$dir" -depth -type d -exec rmdir {} \;
        [ -d "$dir" ] || echo "clean: removed $dir: only empty folders"
    fi
done
