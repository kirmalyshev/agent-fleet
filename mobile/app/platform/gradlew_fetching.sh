#!/usr/bin/env bash
# Put in gradlew's place by gradle_fetch.sh, the real one beside it: Gradle's downloads first, tried
# three times, then the call that was asked for, once.
set -uo pipefail
dir=$(cd "$(dirname "$0")" && pwd)
n=0
for wait in 20 60 ''; do
  n=$((n + 1))
  # TEMP experiment
  off=; if [ $n -le "${FAIL_FETCHES:-0}" ]; then off=--offline; fi
  if "$dir/gradlew.real" $off --project-dir "$dir" --init-script "$dir/fetch.gradle" \
    --no-configuration-cache fleetFetch; then
    got() { find "${GRADLE_USER_HOME:-$HOME/.gradle}/caches/modules-2/files-2.1" -type f | awk -F/ '{print $(NF-4)":"$(NF-3)":"$(NF-2)"  "$NF}' | sort; }
    got >/tmp/before
    "$dir/gradlew.real" "$@"; code=$?
    echo "=== TEMP: fetched $(wc -l </tmp/before) files; the build downloaded these after it:"
    comm -13 /tmp/before <(got)
    exit $code
  fi
  [ -n "$wait" ] || break
  echo "gradlew: the downloads failed; again in $wait s" >&2
  sleep "$wait"
done
echo "gradlew: the downloads failed three times" >&2
exit 1
