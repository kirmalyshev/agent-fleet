Find out how this repository already cleans up after a worktree, then propose what agent-fleet
needs from it. Its owner decides what changes: bring nothing into their repository unasked.

Two steps, never in one go. First look for an open pull request about the fleet's cleanup: if
there is one, report it and stop.

**Step 1: analyse by reading. Run none of the repository's commands. No branch, no file in the
repository, no pull request.** Report:

- What exists: how a worktree is made, started, stopped, cleaned and listed here, with the file
  and the command for each (`dev`, Makefile, package scripts, compose files, CI,
  `.agent-fleet/`, a fleet.toml).
- What is particular here: shared databases, containers, ports, volumes, generated files,
  caches, secrets, submodules, processes that outlive a run, rules in README, AGENTS.md and CI.
- What you did not run: every command you found by reading says "found, not tried".
- What is missing, and what that costs as far as reading shows it. "Nothing is missing" is a good
  result.

**Step 2: propose, then wait.** Number the proposals. For each: the existing file or command it
improves, the repository's own pattern it follows, about how many lines, what it gains and what
happens without it. In order of preference: use an existing command as it is; improve it; add a
subcommand to the existing tool, in its language and style, with its kind of tests. A new file is
the last resort, a proposal of its own that names that one file. A repository with no tooling
works with the fleet's defaults: propose no `dev` unless its owner asks for one.

The yes is the repository owner's, not yours and not your lead's: send the report and the
proposals to your lead, ask them to put it to the owner, and wait. Build nothing without a reply
that accepts it. No reply is no.

**After the yes:** build only what was accepted, in one DRAFT pull request. Never merge it and
never mark it ready.

- The fleet reaches the repository's own commands by configuration, so a repository that has
  them needs no new script: `ready` and `retire` take a program of the repository and arguments
  (`"./dev retire"`; no shell; the worktree's path comes after them), `[sweep] clean` and `left` a
  list (`["./dev", "clean"]`). They go in `.agent-fleet/fleet.toml`, committed on the default
  branch. Holding only `ready`, `retire`, `[sweep]` and `[heavy]`, it adds to the machine's file;
  with any other key it replaces that file, so add none. It is a file too: a proposal of its own
  unless the repository has one.
- Before a `retire` command the fleet refuses uncommitted changes, unpushed work in a repository
  or submodule inside the tree, and a tree an agent or a shell stands in. A locked tree and commits
  on no branch are the command's to refuse.
- A script found by its place is `.agent-fleet/ready.sh`, `retire.sh`, `clean.sh` or `left.sh`;
  `agent-fleet repo sample --print <ready|retire|clean|left>` says what the fleet passes each and
  what it must still refuse. It only calls the repository's tools, in under 30 lines.
- A new script file the owner accepted carries a line `# agent-fleet:accepted <where they said
  yes>`; `agent-fleet repo check` reports a new one without it.
- Keep every refusal the existing scripts make. The fleet's own checks do not cover every path:
  a script still refuses a tree some other process works in.
- Prove each change on a throwaway worktree: a clean tree goes with all it had, a tree with
  uncommitted or unpushed work stays, and another tree's services and data are untouched.
