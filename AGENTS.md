# agent-fleet: notes for agents

- One crate, one binary. `src/` holds the code, `docs/PROTOCOL.md` the spec, `schema/` the
  generated JSON Schema.
  The apps are the exception: `desktop/` and `mobile/` (the phone app), each a workspace of its
  own with its own checks ([desktop/README.md](desktop/README.md),
  [mobile/README.md](mobile/README.md)).
- Who owns which rule, and words with several meanings: [docs/CONTEXTS.md](docs/CONTEXTS.md).
  A rule of a context lives in one place there; the others ask it.
- Adding a program, a provider, a platform, an event type, a host pass or a number:
  [docs/EXTENDING.md](docs/EXTENDING.md) has the steps.
- Two modules of `src/` do not use each other both ways: what both need goes below both.
  `tests/module_pairs.rs` refuses a new pair and says what to do; a pair you undo leaves
  `tests/module_pairs.txt`.
- What is true of one agent program is a field of `Program` (`src/program.rs`), answered in
  `programs/<kind>.toml` when a file can say it, else in `src/program/<kind>.rs`; a new one in
  code starts as a copy of `src/program/template.rs`. Do not
  compare a kind with a name elsewhere: `tests/program_names.rs` counts the names and refuses
  more. A provider of API keys is a file in `src/provider/` and a line in `PROVIDERS`.
- What depends on the operating system is asked of `src/platform.rs` and answered in each file of
  `src/platform/`. No new `cfg(target_os)` or `/proc` elsewhere: the same test counts them. A
  change there compiles for the Mac too: `scripts/clippy-mac.sh`.
- A new event type = a variant in `src/event.rs` (`Known`, `type_name`, `writers`) + a case in
  `State::apply` (`src/state.rs`) + a row in `docs/PROTOCOL.md` + `agent-fleet api schema >
  schema/agent-fleet.schema.json`. The schema test fails until the last step is done.
  An event only one context reads gets its case in that context's `fold_<context>`
  (`src/state/<context>.rs`) and its variant in the dispatch arm `fold_one` sends there; a test
  fails while the two lists differ. A context with no `fold_<context>` yet gets one, and its file
  goes in that test's file list.
- The reducer is pure: no I/O, no clock. Test it by folding events. Its code (`src/state.rs`,
  `src/state/`) calls none of review, doctor, stuck, chores, broadcast and idle, built on it;
  its tests may read a folded state through them.
- The wire rule. Event types refuse unknown fields (`#[serde(deny_unknown_fields)]`); `State`
  does not. The hub and the hosts update at different times, in either order, and every host
  must be able to roll back. So a new field, variant or shape ships in two PRs wherever an older
  binary must read what a newer one wrote (events always; state files when a rollback reads
  them). (1) Readers accept both shapes; every writer still writes the old one (a new `Option`
  field is `#[serde(default, skip_serializing_if = "Option::is_none")]` and stays `None`), with
  a test that reads the old shape. (2) Only after (1) runs on the hub and every host, a later PR
  switches the writer. A new `State` or on-disk field needs `#[serde(default)]`, so an old
  snapshot or file still loads. Falsified the day the event types stop refusing unknown fields.
- Explicit state machines. Applies when you add or reshape something with three or more states:
  one value with named states, one transition table, data of one state on that state. Every
  writer checks the table and refuses a move it does not list, and a late event of an older
  attempt. A transition has no side effects. Independent flags stay separate booleans. Falsified
  by: state spread over flags or `Option`s that allow an impossible combination, a write that
  skips the table, or an older attempt's event changing the state. Why and how:
  [docs/STATE-MACHINES.md](docs/STATE-MACHINES.md).
- Disk pressure is the fleet's job: never ask a person to delete regenerable data (build
  output, caches, a retired agent's scratch, a clean pushed worktree). Under the floor the host
  deletes it itself (`sweep::relieve`); a person decides only on unique work. Each worktree builds in its
  own `target/` (`.agent-fleet/ready.sh`, #590: a shared target dir ran one tree's test binary in
  another and reported it green); retire removes it with the tree. Never set `CARGO_TARGET_DIR`
  (it overrides the tree's config) and never make another build dir.
- What a change owes (onboarding, diagrams, statistics, analyses, docs, roll back and more) comes
  from its files: `scripts/merge-gate.sh --owes` (`--owes <path>...` for a plan). A big change's
  plan begins with the list, and the operator sees the finished answers once; a reviewer asks
  whether each reason is true, not only there.
- Before a commit: `cargo fmt` and the tests of what you changed, by name. The whole `cargo test`
  and clippy run on GitHub at every push; a change is ready when they are green there.
  `scripts/clippy-mac.sh` and what GitHub cannot show are run by hand.
- This repo is public. No hostnames, user or home paths, tokens, or private project names in
  code, docs, tests or commit messages.
- [CONTRIBUTING.md](CONTRIBUTING.md) has the code map, the conventions, what a PR body states
  and how CI runs. The command table in docs/GUIDE.md comes from `agent-fleet --help`.
