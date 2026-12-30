#!/bin/sh
# The live tmux tests on a Mac (#1528), as .github/workflows/tmux-mac.yml runs them.
set -eu
command -v tmux >/dev/null ||
  HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_INSTALL_CLEANUP=1 brew install tmux
tmux -V
# A missing tmux must fail the tests, not skip them.
export AGENT_FLEET_REQUIRE_TMUX=1
# Each `cargo test` runs whatever the one before it said, and one red test makes the script red.
red=0
# Not every one has tmux in its name: tests/mac_tmux_workflow.rs finds each file that starts a
# tmux server and wants it named here.
cargo test --no-fail-fast --bins -- tmux a_turn_shorter_than_a_read standin:: lost_server_tests:: retire::mux_left:: || red=1
cargo test --no-fail-fast --test two_hosts --test remote_pane --test dev_env --test setup_tmux --test setup_tmux_again --test watch || red=1
exit "$red"
