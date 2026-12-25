Give this repository the scripts agent-fleet calls, or improve the ones it has.

The scripts live in `.agent-fleet/`: `ready.sh`, `retire.sh`, `clean.sh`, `left.sh`.
Delete the `agent-fleet:sample` line of a script you fill in, else the fleet ignores the script.
`agent-fleet repo sample --print <ready|retire|clean|left>` prints the starting point of each,
with what the fleet passes and what the script must refuse. `agent-fleet repo check` says which
are usable.

First look for an open pull request that adds or changes `.agent-fleet/`. If there is one,
improve that one, or report it and stop: never open a second.

1. Read how the repository starts, stops and cleans itself: README, Makefile, package
   scripts, compose files, CI, and the scripts already in `.agent-fleet/`.
2. Missing scripts: write only those that have something to do here. A repository with no
   database, container or slot needs no `retire.sh`, and the pull request says so. Call the
   repository's own command where it has one; never copy its logic. Where it has services or
   databases and no such command, propose a small `dev` with `up`, `down`, `db drop`, `clean`
   and `ls`, only the parts it needs, with a slot (ports, database name) of each worktree's
   own.
3. Scripts that are there: check them and improve what brings the most. Is anything left
   behind after a retire? Does a new worktree start ready to work, and how long does that
   take? Does it refuse unsaved or unpushed work? Does it work with several agents at once?
   Measure before and after. Nothing worth changing is a good answer: then open no pull
   request and report it in one line.
4. Prove each script on a throwaway worktree with throwaway data of its own: a clean tree goes
   with all it had, a tree with uncommitted or unpushed work stays, and another tree's services
   and data are untouched.
5. Open one DRAFT pull request with a table: script, what it does, what it saves (seconds, GB,
   leftovers), what was not proven. Never merge it, never mark it ready, and never add a
   `.agent-fleet/fleet.toml` (it replaces the person's own).
