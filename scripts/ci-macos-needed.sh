#!/bin/sh
# Whether a PR takes the macOS build before its merge (#1433). Reads the changed paths on stdin,
# one per line, run from the checkout's root, and prints `true` when one deletes data, stops
# processes, updates the binary, holds code only macOS compiles, or is the CI that decides this;
# else `false`. An empty diff prints `true`. A push to main always runs the macOS build.
#
# A file listed by name takes the build on any change. Of another .rs file only the changed lines
# count (#1563): ci-macos-lines.py reads them in the diff from $1 (default HEAD^1) to $2 (HEAD).
set -eu
base=${1:-HEAD^1}
head=${2:-HEAD}

needed=false
seen=false
while IFS= read -r path || [ -n "$path" ]; do
  [ -n "$path" ] || continue
  seen=true
  case $path in
    src/kill.rs | src/retire.rs | src/sweep.rs | src/scan.rs | src/spawn.rs | src/mux.rs) needed=true ;;
    src/kill/* | src/retire/* | src/sweep/* | src/scan/* | src/spawn/* | src/mux/* | src/merge/*) needed=true ;;
    src/worktree.rs | src/tmpdir.rs | src/cache.rs | src/transcripts.rs) needed=true ;;
    src/heavy.rs | src/dev.rs | src/update.rs | src/hostseal.rs | src/merge.rs | src/rotate.rs) needed=true ;;
    src/host/retire.rs | src/host/disk.rs | src/host/delivery.rs) needed=true ;;
    src/host/presence.rs | src/host/restart.rs | src/host/quota.rs) needed=true ;;
    src/cli/kill.rs | src/cli/teardown.rs | src/tui.rs | src/job.rs) needed=true ;;
    .github/workflows/rust.yml | .github/actions/* | scripts/ci-macos-needed.sh | scripts/ci-macos-lines.py) needed=true ;;
    *.rs)
      # Only an explicit `false` skips: a reader that fails proves nothing.
      lines=$(python3 -I "$(dirname "$0")/ci-macos-lines.py" "$base" "$head" "$path" </dev/null) ||
        lines=true
      [ "$lines" = false ] || needed=true
      ;;
  esac
done
[ "$seen" = true ] || needed=true
echo "$needed"
