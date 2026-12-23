#!/bin/sh
# Whether a PR takes the macOS build before its merge (#1433). Reads the changed paths on stdin,
# one per line, run from the checkout's root, and prints `true` when one deletes data, stops
# processes, updates the binary, holds code only macOS compiles, or is the CI that decides this;
# else `false`. An empty diff prints `true`. A push to main always runs the macOS build.
#
# tests/ci_workflow.rs fails when a file not listed here gains a delete or a signal.
set -eu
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
<<<<<<< HEAD
    src/cli/kill.rs | src/cli/teardown.rs | src/tui.rs) needed=true ;;
    .github/workflows/rust.yml | .github/actions/* | scripts/ci-macos-needed.sh) needed=true ;;
=======
    src/cli/kill.rs | src/cli/teardown.rs | src/tui.rs | src/job.rs) needed=true ;;
    .github/workflows/rust.yml | scripts/ci-macos-needed.sh) needed=true ;;
>>>>>>> c670d5e (ci: src/job.rs is in the macOS list, so main is green again (Refs #1433))
    *.rs)
      # A `cfg` attribute Linux does not compile; a `cfg!` branch compiles everywhere.
      if [ -f "$path" ] && grep -qE \
        '^[^/!]*(target_os *= *"macos"|not\(target_os *= *"linux"\)|target_vendor *= *"apple")' \
        "$path"; then
        needed=true
      fi
      ;;
  esac
done
[ "$seen" = true ] || needed=true
echo "$needed"
