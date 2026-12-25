#!/bin/sh
# The verdict of .github/workflows/tmux-mac.yml (#1528), from FIRST_* and AGAIN_*, its two tries:
# `STARTED` is `true` when a machine took the job, `RESULT` is the job's result.
set -eu
title="The tmux tests fail on macOS"
run="${GITHUB_SERVER_URL:-https://github.com}/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID"
if [ "${FIRST_STARTED:-}" = true ]; then
  result=$FIRST_RESULT
elif [ "${AGAIN_STARTED:-}" = true ]; then
  result=$AGAIN_RESULT
else
  echo "::warning title=No machine::no Apple Silicon runner took either try: the tmux tests did not run"
  exit 0
fi
[ "$result" != success ] || exit 0
body="The \`tmux\` tests did not pass on Apple Silicon at $GITHUB_SHA ($result): $run"
number=$(gh issue list --state open --search "\"$title\" in:title" --json number,title \
  --jq "[.[] | select(.title == \"$title\")][0].number // empty")
if [ -n "$number" ]; then
  gh issue comment "$number" --body "$body"
else
  gh issue create --title "$title" --body "$body"
fi
