Give this repository the scripts agent-fleet calls, or improve the ones it has.

The scripts live in `.agent-fleet/`: `ready.sh`, `retire.sh`, `clean.sh`, `left.sh`.
Delete the `agent-fleet:sample` line of a script you fill in, else the fleet ignores the script.
`agent-fleet repo sample --print <ready|retire|clean|left>` prints the starting point of each,
with what the fleet passes and what the script must refuse. `agent-fleet repo check` says which
are usable.

First look for an open pull request that adds or changes `.agent-fleet/`. If there is one,
improve that one, or report it and stop: never open a second.

1. Take stock before you write anything. Read how the repository starts, stops and cleans
   itself: README, `dev`, Makefile, package scripts, compose files, CI, any `scripts/*clean*`
   and `*retire*`, `[chores.sweep]` in a fleet.toml, and the scripts already in
   `.agent-fleet/`. List every tool that cleans, retires, stops, drops a database, sweeps or
   lists (`./dev clean`, `./dev down`, `./dev db drop`, `./dev sweep`, `./dev ls`).
2. Wrappers only. A script in `.agent-fleet/` calls those tools and adds only the fleet's own
   contract: its arguments, its exit codes and the refusals the tool lacks. Logic the
   repository lacks, for example retiring one named worktree, goes into its own tool as a
   subcommand with tests, never into `.agent-fleet/`. A whole `retire.sh` can be this:

   ```sh
   #!/bin/sh
   set -eu
   (cd "$1" && ./dev down && ./dev db drop)
   if [ "${2:-}" = --decide=delete ]; then exec git worktree remove --force "$1"; fi
   exec git worktree remove "$1"
   ```

   Keep each script under 30 lines, or say in the pull request why one is longer. Write only
   the scripts that have something to do here: a repository with no database, container or
   slot needs no `retire.sh`, and the pull request says so. Where it has services or databases
   and no tool for them, propose a small `dev` with `up`, `down`, `db drop`, `clean` and `ls`,
   only the parts it needs, with a slot (ports, database name) of each worktree's own.
3. Scripts that are there: check them and improve what brings the most. Is anything left
   behind after a retire? Does a new worktree start ready to work, and how long does that
   take? Does it refuse unsaved or unpushed work? Does it work with several agents at once?
   Measure before and after. Nothing worth changing is a good answer: then open no pull
   request and report it in one line.
4. Prove each script on a throwaway worktree with throwaway data of its own: a clean tree goes
   with all it had, a tree with uncommitted or unpushed work stays, and another tree's services
   and data are untouched.
5. Open one DRAFT pull request with two tables. The stock-take: tool, what it already does,
   which fleet script calls it. The result: script, what it does, what it saves (seconds, GB,
   leftovers), what was not proven. Never merge it, never mark it ready, and never add a
   `.agent-fleet/fleet.toml` (it replaces the person's own).
