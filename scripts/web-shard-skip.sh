#!/bin/sh
# Whether a web shard of CI has anything to test for this change (#1563). It says `skip=true` to
# $GITHUB_OUTPUT only when every changed path is one the web tests are known not to read, and
# prints why either way. Anything else runs: a new path, or a list that cannot be read.
# Run in the merge commit a pull request's job checks out, two commits deep.
set -u

run() {
  echo "web tests run: $1"
  exit 0
}

[ "${GITHUB_EVENT_NAME:-}" = pull_request ] || run "not a pull request"
git rev-parse -q --verify 'HEAD^2' >/dev/null || run "HEAD is not a merge commit"
# `--no-renames`: a file moved out of web/ must still show where it was.
changed=$(git diff --name-only --no-renames 'HEAD^1' HEAD) || run "the changed files cannot be read"
[ -n "$changed" ] || run "no changed file is listed"

set -f
IFS='
'
for file in $changed; do
  case $file in
  # What the web tests read outside web/; the shards' sparse checkout has the same.
  src/board-next.html | src/board-late.js | src/board-term.js | src/board-font-*.woff2 | src/board-next.licenses.md | src/board-csp.txt)
    run "they read $file"
    ;;
  src/* | tests/* | docs/* | schema/* | desktop/* | mobile/* | programs/* | packaging/* | agents/*) ;;
  Cargo.toml | Cargo.lock | build.rs) ;;
  */*) run "$file is not known to be unread" ;;
  *.md) ;;
  *) run "$file is not known to be unread" ;;
  esac
done

echo "web tests skipped: they read none of the changed files"
echo "$changed" | sed 's/^/  /'
echo skip=true >>"$GITHUB_OUTPUT"
