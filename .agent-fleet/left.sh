#!/bin/sh
# agent-fleet:accepted #2001
# The fleet runs this in the main checkout, after clean.sh. It lists what belongs to no worktree,
# "<bytes> <path>" a line, and deletes nothing: here, a folder left in a directory of this
# repository's worktrees that git no longer knows as one.
# (Dev slots of deleted worktrees are the host sweep's: it drops them itself.)
set -eu

main=$(pwd -P)
name=${main##*/}
common=$(cd "$(git rev-parse --git-common-dir)" && pwd -P)
known=$(git worktree list --porcelain | sed -n 's/^worktree //p')

# The directories named for this repository that hold its worktrees.
dirs=$({
    printf '%s\n' "$HOME/.herdr/worktrees/$name"
    printf '%s\n' "$known" | while IFS= read -r w; do
        p=${w%/*}
        [ "${p##*/}" != "$name" ] || printf '%s\n' "$p"
    done
} | while IFS= read -r p; do [ ! -d "$p" ] || (cd "$p" && pwd -P); done | sort -u)

printf '%s\n' "$dirs" | while IFS= read -r p; do
    [ -n "$p" ] || continue
    for d in "$p"/*; do
        [ -d "$d" ] && [ ! -L "$d" ] && [ "$d" != "$main" ] || continue
        # A worktree, or a folder that holds one.
        printf '%s\n' "$known" | D="$d" awk '$0 == ENVIRON["D"] || index($0, ENVIRON["D"] "/") == 1 { f = 1 } END { exit !f }' && continue
        # A clone, or a worktree of another repository of the same name.
        [ ! -d "$d/.git" ] || continue
        if [ -f "$d/.git" ]; then
            case $(cat "$d/.git") in "gitdir: $common/"*) ;; *) continue ;; esac
        fi
        kb=$(du -sk "$d" 2>/dev/null | cut -f1)
        echo "$((${kb:-0} * 1024)) $d"
    done
done
