#!/bin/sh
# The live tmux tests on a Mac (#1528), as .github/workflows/tmux-mac.yml runs them.
set -eu
command -v tmux >/dev/null ||
  HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_INSTALL_CLEANUP=1 brew install tmux
tmux -V
# A missing tmux must fail the tests, not skip them.
AGENT_FLEET_REQUIRE_TMUX=1 exec cargo test --bins -- tmux
