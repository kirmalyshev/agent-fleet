#!/bin/sh
# #2234: `agent-fleet setup` with the program Homebrew really gives: `brew install` from the tap,
# then scripts/setup-e2e.sh as it is at the installed release's tag, since main's asks for things
# an older program does not have. It ends with the times and what `setup --check` said. It
# installs agent-fleet and what the formula depends on, so run it on a machine made for it.
# With `tmux` it installs tmux too and runs scripts/setup-released-tmux.sh, which is this
# checkout's: no release has such a script.
# Usage: scripts/setup-released.sh [herdr|tmux]
set -eu
mux=${1:-herdr}
case $mux in herdr | tmux) ;; *) echo "usage: $0 [herdr|tmux]" >&2; exit 2 ;; esac
here=$(cd "$(dirname "$0")" && pwd)
d=$(mktemp -d)
start=$(date +%s)
since() { echo $(($(date +%s) - start)); }
brew install kirmalyshev/tap/agent-fleet
[ "$mux" = herdr ] || brew install tmux
installed=$(since)
fleet=$(brew --prefix)/bin/agent-fleet
version=$("$fleet" --version | awk '{print $2}')
case $mux in
tmux)
  script=$here/setup-released-tmux.sh
  done_line="setup-tmux: the coordinator is up"
  done_word="the coordinator up"
  ;;
*)
  script=$d/setup-e2e.sh
  done_line="setup-e2e: every first step ticked"
  done_word="every First step ticked"
  curl -fsSL -o "$script" \
    "https://raw.githubusercontent.com/kirmalyshev/agent-fleet/$version/scripts/setup-e2e.sh"
  ;;
esac

# `tee` would hide the script's exit code, and `sh` has no `pipefail`.
{
  code=0
  sh "$script" "$fleet" 2>&1 || code=$?
  echo "$code" >"$d/code"
} | while IFS= read -r line; do
  printf '%s\n' "$line"
  printf '%s\n' "$line" >>"$d/log"
  case $line in "$done_line"*) since >"$d/ticked" ;; esac
done
code=$(cat "$d/code")

# What the first `setup --check` said: up to the next command or the script's own word.
checked() {
  awk '/^\$ agent-fleet setup --check$/ && !seen { on = 1; seen = 1; print; next }
    /^(\$ |setup-e2e:|setup-tmux:)/ { on = 0 }
    on' "$d/log"
}
summary() {
  echo "agent-fleet $version from Homebrew"
  echo "brew install: $installed s"
  if [ -e "$d/ticked" ]; then
    echo "from brew install to $done_word: $(cat "$d/ticked") s"
  else
    echo "never came to $done_word"
  fi
  echo "to the last step of the $mux run (exit $code): $(since) s"
  checked
}
echo
summary | tee "$d/summary"
if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
  { echo '```'; cat "$d/summary"; echo '```'; } >>"$GITHUB_STEP_SUMMARY"
fi
exit "$code"
