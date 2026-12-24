#!/bin/sh
# Whether a PR takes the macOS build before its merge (#1433). Reads the changed paths on stdin,
# one per line, run from the checkout's root, and prints `true` when one deletes data, stops
# processes, updates the binary, holds code only macOS compiles, or is the CI that decides this;
# else `false`. An empty diff prints `true`. A push to main always runs the macOS build.
#
# A changed .rs file not listed here counts too when its code outside the test module deletes or
# signals; tests/ci_workflow.rs holds this to every file of src/.
set -eu
calls='remove_dir|remove_file|libc::kill|killpg|\.kill\(\)|start_kill|"worktree", "remove"'

# The lines of $1 outside its test modules and its comment lines. A test module is one line
# (`mod x;`) or ends at the `}` in column 0.
product() {
  awk 'inside { if (/^}/) inside = 0; next }
       held != "" {
         if (/^(pub\(crate\) )?mod /) { held = ""; inside = /\{$/; next }
         print held; held = ""
       }
       /#\[cfg\(test\)\]$/ { held = $0; next }
       !/^[[:space:]]*\/\// { print }' "$1"
}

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
    .github/workflows/rust.yml | .github/actions/* | scripts/ci-macos-needed.sh) needed=true ;;
    *.rs)
      # A `cfg` attribute Linux does not compile; a `cfg!` branch compiles everywhere.
      if [ -f "$path" ] && grep -qE \
        '^[^/!]*(target_os *= *"macos"|not\(target_os *= *"linux"\)|target_vendor *= *"apple")' \
        "$path"; then
        needed=true
      fi
      case $path in
        tests/* | */tests/* | */tests.rs) ;;
        *)
          # A file that cannot be read proves nothing.
          if [ -f "$path" ]; then
            if ! code=$(product "$path"); then
              needed=true
            elif printf '%s\n' "$code" | grep -qE "$calls"; then
              needed=true
            fi
          fi
          ;;
      esac
      ;;
  esac
done
[ "$seen" = true ] || needed=true
echo "$needed"
