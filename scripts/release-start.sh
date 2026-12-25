#!/bin/sh
# Starts the build of one release (#2003), for `.github/workflows/release.yml`: makes the branch
# release-candidate/$VERSION at $COMMIT and dispatches release-build.yml on it. The build deletes
# the branch when it ends; one left by a build that could not is deleted here.
# Environment: GH_REPO, COMMIT, VERSION, GITHUB_RUN_ID (the run that has the notes).
set -eu
workflow=release-build.yml
runs() { gh run list --workflow "$workflow" --branch "$1" --limit 20 --json status --jq "$2"; }

refs=$(gh api "repos/$GH_REPO/git/matching-refs/heads/release-candidate/" --jq '.[].ref')
for ref in $refs; do
  old=${ref#refs/heads/}
  going=$(runs "$old" '[.[] | select(.status != "completed")] | length')
  if [ "$going" != 0 ]; then
    echo "::error::$old is being built: this start does nothing. Press again when it has ended."
    exit 1
  fi
  echo "$old was left by an ended build: deleted"
  gh api -X DELETE "repos/$GH_REPO/git/$ref"
done

branch=release-candidate/$VERSION
# The newest run of that name so far: an earlier try of the same version left some.
newest() { runs "$branch" '.[0].databaseId // 0'; }
before=$(newest)
# Refused when the branch exists: two starts cannot both make it.
gh api "repos/$GH_REPO/git/refs" -f "ref=refs/heads/$branch" -f "sha=$COMMIT" >/dev/null
undo() {
  echo "::error::$1: $branch is deleted and nothing was released. Pressing again is safe."
  gh api -X DELETE "repos/$GH_REPO/git/refs/heads/$branch"
  exit 1
}
gh workflow run "$workflow" --ref "$branch" -f "notes_run=$GITHUB_RUN_ID" || undo "the build was not started"
# Not left until its run is listed: the next start takes a branch without one for left behind.
tries=0
while [ "$(newest)" -le "$before" ]; do
  tries=$((tries + 1))
  [ "$tries" -le 60 ] || undo "the build's run did not appear"
  sleep "${WAIT:-5}"
done
echo "$VERSION at $COMMIT: the run \"Release build\" on $branch builds and publishes it." >>"$GITHUB_STEP_SUMMARY"
