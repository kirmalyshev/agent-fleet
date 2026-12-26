#!/bin/sh
# Starts the build of one release (#2003), for `.github/workflows/release.yml`: makes the branch
# release-candidate/$VERSION at $COMMIT and dispatches release-build.yml on it. The build deletes
# the branch when it ends; one left by a build that could not is deleted here. GitHub's list of a
# branch's runs can be minutes behind: a build once started is never taken for none because of it.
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
  age=$(gh api "repos/$GH_REPO/activity?ref=$ref&activity_type=branch_creation" \
    --jq '.[0] | if . == null then "unknown" elif now - (.timestamp | sub("\\.[0-9]+"; "") | fromdate) < 900 then "young" else "old" end')
  case $age in
    old) ;;
    young)
      echo "::error::$old is less than 15 minutes old: its build may run though none is listed. Press again later."
      exit 1
      ;;
    *)
      echo "::error::GitHub does not say when $old was made. If no build of it runs, delete it: git push origin :$old"
      exit 1
      ;;
  esac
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
said=$(gh workflow run "$workflow" --ref "$branch" -f "notes_run=$GITHUB_RUN_ID" 2>&1) || {
  printf '%s\n' "$said"
  undo "the build was not started"
}
printf '%s\n' "$said"
url=$(printf '%s\n' "$said" | sed -n 's|.*\(https://[^ ]*/actions/runs/[0-9][0-9]*\).*|\1|p' | tail -n 1)
# Waits, so that the next start finds the run. From here on the branch stays: a build has been
# started, and it deletes the branch itself.
seen() {
  if [ -n "$url" ]; then
    gh run view "${url##*/}" --json status >/dev/null
  else
    [ "$(newest)" -gt "$before" ]
  fi
}
tries=0
until seen; do
  tries=$((tries + 1))
  if [ "$tries" -gt 60 ]; then
    if [ -n "$url" ]; then
      echo "::warning::GitHub does not show the build's run yet. It was started, and $branch stays: $url"
      break
    fi
    echo "::error::the build was started, but no run of it is listed: $branch stays. Look under Actions before pressing again."
    exit 1
  fi
  sleep "${WAIT:-5}"
done
echo "$VERSION at $COMMIT: the run \"Release build\" on $branch builds and publishes it. $url" >>"$GITHUB_STEP_SUMMARY"
