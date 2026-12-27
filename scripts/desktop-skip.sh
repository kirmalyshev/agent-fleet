#!/bin/sh
# Whether a job of the desktop app's workflow has anything to check for this change (#1563):
# `desktop-skip.sh linux|bundle-linux|bundle-windows`. It says `skip=true` to $GITHUB_OUTPUT only
# on a pull request whose every changed path is one the job is known not to read, and prints why,
# to the run's summary too. Anything else runs: a push, a release's `workflow_dispatch`, a new
# path, a list that cannot be read. `bundle-macos` does not ask: its label is a request.
# Run in the merge commit a pull request's job checks out, two commits deep.
set -u
job=${1:-}

say() {
  echo "$1"
  echo "$1" >>"${GITHUB_STEP_SUMMARY:-/dev/null}"
}
run() {
  say "desktop $job runs: $1"
  exit 0
}

case $job in linux | bundle-linux | bundle-windows) ;; *) run "not a job this knows" ;; esac
[ "${GITHUB_EVENT_NAME:-}" = pull_request ] || run "not a pull request"
git rev-parse -q --verify 'HEAD^2' >/dev/null || run "HEAD is not a merge commit"
# `--no-renames`: a file moved out of desktop/ must still show where it was.
changed=$(git diff --name-only --no-renames 'HEAD^1' HEAD) || run "the changed files cannot be read"
[ -n "$changed" ] || run "no changed file is listed"

set -f
IFS='
'
for file in $changed; do
  # What this job reads. A test holds it against what the code includes.
  case "$job $file" in
  *" desktop/"*.md) ;;
  *" desktop/"* | *" rust-toolchain.toml" | *" .github/workflows/desktop.yml" | *" scripts/desktop-skip.sh" | \
    "linux scripts/apt-install.sh" | "bundle-linux scripts/apt-install.sh")
    run "it reads $file"
    ;;
  # The app's tests: the board's title, and the fleet's version.
  "linux web/index.html" | "linux src/board-next.html" | "linux Cargo.toml") run "it reads $file" ;;
  # What the carried agent-fleet is built with. Its source alone never started this workflow.
  "bundle-linux Cargo.toml" | "bundle-linux Cargo.lock" | "bundle-linux build.rs" | "bundle-linux src/version.rs" | "bundle-linux src/page_source.rs" | \
    "bundle-linux scripts/check-page.sh")
    run "it reads $file"
    ;;
  # The pinned Bun, which bundles.
  "bundle-linux web/package.json" | "bundle-windows web/package.json") run "it reads $file" ;;
  esac
  # What none of the above reads; anything else is not known, so it runs.
  case $file in
  src/* | tests/* | docs/* | schema/* | mobile/* | programs/* | packaging/* | agents/*) ;;
  web/* | scripts/* | desktop/*.md | .github/workflows/* | .agent-fleet/*) ;;
  Cargo.toml | Cargo.lock | build.rs) ;;
  */*) run "$file is not known to be unread" ;;
  *.md) ;;
  *) run "$file is not known to be unread" ;;
  esac
done

say "desktop $job skipped: it reads none of the changed files: $(echo $changed | tr '\n' ' ')"
echo skip=true >>"$GITHUB_OUTPUT"
