# Contributing

Issues and pull requests are welcome. For a large change, open an issue first so we can agree on
the shape before you write it.

## Set up

You need Rust with rustup: `rust-toolchain.toml` pins the version, and rustup installs it on first
use. To run the fleet itself you also need the tools in the guide's
[Prerequisites](docs/GUIDE.md#prerequisites); the tests do not need herdr, `gh` or a running hub.

```sh
git clone https://github.com/kirmalyshev/agent-fleet
cd agent-fleet
cargo build
```

## Build, test, lint

Before every commit, run `cargo fmt` and the tests of what you changed, by name:

```sh
cargo fmt
cargo test --bin agent-fleet <name>    # a test in src/
cargo test --test <file> <name>        # a test in tests/
```

The whole `cargo test` and `cargo clippy --all-targets -- -D warnings` run on GitHub at every push,
on Linux, and the tests on macOS once it is on `main`. A change is ready when they are green there.
Run `scripts/clippy-mac.sh`, and what GitHub cannot show, by hand.

Each worktree builds into its own `target/` (cargo's default; retire removes it with the tree).
Never point two worktrees at one target dir (`build.target-dir`, `CARGO_TARGET_DIR`): the test
binary's name does not depend on the checkout and cargo judges it fresh by source mtimes, so
one tree's `cargo test` or clippy can run on another tree's build and report its result (#590).
A full `cargo test` then fails in `this_test_binary_was_built_from_this_tree`; a filtered run, a
`--test` target and clippy are not caught, so the rule is the fix and the test only a tripwire.
A fleet spawn gets this from `.agent-fleet/ready.sh` (`target-dir = "target"` in the tree's
`.cargo/config.toml`, which also keeps it small); `CARGO_TARGET_DIR` in the environment still wins.

In a run of the tests git starts no upkeep of its own after a commit, a fetch or a merge: nobody
waits for it, and it can write into a folder a test takes away (#2306). `GIT_CONFIG_SYSTEM` names
`tests/no-upkeep.gitconfig` for that, on GitHub, in the merge gate and in a tree `ready.sh` set up; a
test that wants the upkeep says `git config maintenance.auto true` in its clone.

`scripts/lint-agents.sh [head]` flags the mechanical cases of the AGENTS.md rules in your diff against `origin/main` (a new event field without `serde(default, skip_serializing_if)`, a new `Known` variant without its PROTOCOL row, a new signal or delete call site outside the modules that own the proofs, #902) and refuses an added conflict marker in any text file; CI runs it on both platforms. Silence a false positive with `// lint-allow(wire|event|proof): <reason>` on or above the line.

Try a change against a throwaway fleet, never against one you depend on. `./dev` gives each
worktree its own, from `.agent-fleet/dev.toml` (details in [docs/DEV.md](docs/DEV.md#this-repositorys-own-devtoml)):

```sh
./dev up hub                          # builds this checkout, starts a hub on this worktree's port
set -a; eval "$(./dev env)"; set +a   # this shell's agent-fleet talks to it
./dev up host                         # optional: a scratch host with a tmux server of its own
./dev down --release                  # stops them and deletes the throwaway data
```

A trial that starts Codex gives it a `CODEX_HOME` of the trial's own, never yours, and writes
`app-server-daemon/settings.json` there before the first start:

```json
{"updater": {"autoUpdateEnabled": false}}
```

Else Codex can start an updater that outlives the trial. Its `codex app-server` can stay too:
`agent-fleet kill` refuses it, as any agent program outside a trial server (#3082).

`agent-fleet kill` refuses every `agent-fleet` process that proves to be a real instance's
daemon, and an agent must not use a raw `kill`; `./dev down` is how an agent stops the daemons
it started, and `kill` also takes a provable test hub or host (an instance no
`agent-fleet instances` lists, a data dir no registered instance owns, and the data dir
under a temp root or inside the agent's own tree) under the same ownership rules as
anything else in the agent's tree — on macOS, where `XDG_DATA_HOME` is ignored, a test
worker isolates with a temporary `AGENT_FLEET_HOME` or `HOME`. A hub started by hand
still wants a time limit (`timeout 30m agent-fleet hub …`) — a stray one outside the
caller's own worktree stays refused.

## Worktrees

`./dev <cmd>` is `agent-fleet dev <cmd>`, built from your checkout, with `ls` and `clean` limited
to this repository (see the guide's [Clean up worktrees](docs/GUIDE.md#clean-up-worktrees);
`agent-fleet dev ls|clean` covers every connected repository). `./dev ls` lists its worktrees:
branch, PR, commits not in `origin/main`, uncommitted files, and what `clean` would do.
`./dev agents` and `./dev prs` show the agents in this repository and your open PRs with their
health.
`./dev clean` removes the worktrees of merged or closed PRs (after their `dev down --release`),
stops the processes left there, and deletes the finished local branches; it deletes at once. It
also removes a clean, pushed worktree nobody owns that has been idle for 3 days. It needs `gh`
for PR states.

## Code map

One crate, one binary. `docs/PROTOCOL.md` is the spec, `schema/` the generated JSON Schema.
The desktop app is apart, in `desktop/` ([its README](desktop/README.md)): a Tauri window on the
board, built and tested by `.github/workflows/desktop.yml`, not by the commands above. So is the
phone app in `mobile/` ([its README](mobile/README.md), `.github/workflows/mobile.yml`).
On a pull request each job of the desktop workflow asks `scripts/desktop-skip.sh` whether it reads
anything the change touches, and leaves its steps out if not; a new input of the app or of its
installers goes there.

| File | What |
|---|---|
| `src/main.rs` | The binary's entry: the module list, and `main()`. It picks the instance and runs, before any context, `api schema`, the `hook` commands, `init`, the bare `coordinator`, `repo add` and `repo ls`, every `dev` command but `dev ls`, `dev clean`, `dev agents` and `dev prs`, and `tui --all`; then it builds `Ctx` and dispatches every other command: to its handler in `src/cli/`, or inline for `hub`, `mint-token`, `host`, `tui` without `--all`, `dev ls`, `dev clean`, `dev agents`, `dev prs`, `instances`, `ps`, `self-update`, `digest`, `stats`, `proc`, `rename`, `adopt`, `doctor`, `bench`, `state`, `ui`, `run`, `resource` and `role`. Also here: `up_named` (with `renamed_named`), which `Ctx::resolve_agent`, `rename` and `tell` use; `tell_root`, which `doctor` uses; and `write_script`, the test helper the whole crate's tests call. |
| `src/cli.rs` | The command line's clap definitions (`Cli`, `Cmd` and every subcommand enum) and the parsers of argument values (`--expect`, `--until`, `--repo`, …). |
| `src/cli/coordinator.rs` | The coordinator's commands: the machine config that `init`, the bare `coordinator`, `repo add` and `repo ls` read or write (`machine_config`); `coordinator rotate`, which hands the role to a fresh session, with its start, recovery and failure reports; `coordinator tick`. |
| `src/cli/coordinator_move.rs` | `coordinator move` into a T3 Code chat and back, the person's command (#2227), and `coordinator claim`, which the new chat runs. |
| `src/cli/coordinator_pane.rs` | `coordinator <program> --pane` for a program asked about its guard: the pane's own shell runs the command, which is waited for. |
| `src/cli/chat.rs` | `hand-in` and `follow` (#2192): a task from a chat outside the fleet, and waiting for its questions and report. |
| `src/cli/ctx.rs` | `Ctx`, the context every command runs in: the parsed command line and the data directories, the hub client, who `me` is, state and event reads, event writes and ownership writes; its `tui::Fleet` impl, and `screen`, which runs the terminal app with stderr off its screen; `read_token`, `open_board`, `host_name`, `short`. |
| `src/cli/peek.rs` | `peek`: the visible screen of an agent of this machine, read through the multiplexer and printed with no control characters. Nothing on the wire (#1884). |
| `src/cli/found.rs` | `found` (#2193): the agents the fleet does not know, from T3 Code's chats and the hosts' scan. `found/windows.rs` says which tmux pane or Orca terminal a process of this machine sits in, by proof; `found/take.rs` takes a chat in on the person's yes and gives it back. |
| `src/cli/onboard.rs` | `setup` (#1899): `--check` says the programs, sign-ins, settings, hub, host, repositories and coordinator of this machine, each in one line. `onboard/steps.rs` does what is not done and proves each step; `onboard/made.rs` records what was made and takes away only that, by pid and start time. `onboard/board.rs` opens the board once for a `setup` that an agent ran. `onboard/run.rs` keeps the run, the person's yes and the settings files written, in `setup-record.json`; `onboard/stop.rs` says what failed, what is on the computer and what to do. `onboard/chat.rs` offers a new fleet the coordinator as a chat in T3 Code, asks at once for all that needs the person, and moves it (#2227). `onboard/closing.rs` has what the end of a good run says of a repository where nothing could merge, and once to a new fleet (#2823). `onboard/merge_mode.rs` asks who says yes to a merge and writes it (#2823), off while `src/writers.rs` is. `onboard/session.rs` picks the herdr session and says why a coordinator does not start. `onboard/proof.rs` runs the last test (#2151): one small task through the fleet, read from the state, and its agent taken away. `onboard/skill.rs` writes the `fleet` skill (`skills/fleet/SKILL.md`) into the person's own folders for `setup --chat-skill` (on trial), and takes it away. `scripts/setup-e2e.sh` runs it all on a clean HOME. `onboard/units.rs` makes and takes away the systemd user services of `setup --service`. `onboard/steps/moved_hub.rs` stops a run before it starts or writes anything when the host of this computer talks to another hub (#2780). `onboard/steps/migrate.rs` moves a running fleet from panes into services and back (`--no-service`); `onboard/shift.rs` is the table of where that move stands. `scripts/setup-service-e2e.sh` runs the services and the move in a container with its own systemd. |
| `src/cli/peers.rs` | `peer add`, `rm` and `ls`: the links to other hubs (#2570), refused to an agent. |
| `src/cli/phones.rs` | `pair` (the QR code and link, only for a person's terminal) and `devices` (#1853). |
| `src/cli/onboard/downgrade.rs` | `prepare-downgrade` (#2823): what to do on this machine before an older release runs on it; `--apply`, a person's only, takes out of fleet.toml the keys that release refuses. `tests/goes_back.rs` runs `--apply` on GitHub alone. |
| `src/cli/onboard/last_words.rs` | `setup` (#2773): the hub or the host it typed into a pane stopped as it started; its last words from that pane, and for a taken port what to run. |
| `src/cli/remote_board.rs` | `ui` over ssh: who is at the other end (`SSH_CONNECTION`, tmux's current one), whether a person reads the output, the `ssh -N -L` line, and the steps `init`, README and GUIDE share. |
| `src/cli/kill.rs` | `agent-fleet kill`: TERM, then KILL after `--grace`, only to your own processes, orphans `doctor` proved and processes the watch reported hung; a refusal kills nothing and is written as `kill.refused` (spooled when the hub is unreachable); when that write fails for any reason (for example, no writer identity, no token, or the hub refuses it), `kill` prints `refusal not logged` and why. |
| `src/cli/handover.rs` | `hand-over`: sends the folder to this computer's host and prints its answer (#2473). |
| `src/cli/leads.rs` | `leads`: print `lead_advice`'s reading of the hub's state; `--for` reads an issue through `gh`. |
| `src/cli/assess.rs` | `assess`: an issue's title through `gh`, the records from the hub or a log file, and the answer. |
| `src/cli/merges.rs` | `reviewer`, `review-posted`, `verdict` and `merge`: `reviewer` names a PR's reviewer, the next two write the evidence `merge` reads. Why a review or verdict does not count at a sha, naming the fleet.toml cause when the file proves it (the profile has no `review`, or a reviewer is owed but not yet spawned). |
| `src/cli/spawns.rs` | `spawn`, `unqueue` and `handoff`: the `spawn.requested` event, what `unqueue` reports, whether the spawn CLI may still assign a task for a host older than #376, and a handoff's tree and the other shells in the agent's pane. |
| `src/cli/said.rs` | `said ls` and `said forget`: what was said in panes (#2509). |
| `src/cli/take_in.rs` | `take-in` (#3075): writes `agent.adopted` for an agent somebody started by hand, on its lead's or a person's word; says how it was started and how its successor will be. |
| `src/cli/tasks.rs` | `task`, `dep`, `block`, `unblock` and `ask`; `task add`'s claim (`claim_of`) and its `--after` dependencies; `task rm --orphaned`, the one-shot sweep of open tasks with no live owner; the one-shot `migrate` (#785); `repo rm`, which disconnects a repository and cancels its open tasks unless another live host still serves it. |
| `src/cli/teardown.rs` | `agent-fleet sweep`, `keep`, `retire` and `restart`. |
| `src/cli/tells.rs` | `tell`, `broadcast`, `read` and `sent`: who a tell may go to (`tell_to`), the text of a report-kind tell and its refusal while you have unread tells (`report_text`), and the `msg.read` acks of `read` (`read_acks`, also used by `coordinator rotate` and `hook unread`). |
| `src/cli/writes.rs` | The commands that write what #2823 added to the log (`role --leads`, `goal check`, links, the order of projects, proposals), each off behind `writers::WRITERS_ON` and refusing what the fold would drop. |
| `src/event.rs` | The envelope, the event types, strict validation, `api schema`. |
| `src/state.rs` | The pure reducer: `state = fold(events)`. |
| `src/batch.rs` | A batch merge (#2006): its phases, its PRs' states and the one table that moves them, pure. |
| `src/agent_id.rs` | Agent ids, `agent:<host>/<session>/<name>`: `short` (the part after the last `/`, or the whole id when it has none), `agent_host` (the part between `agent:` and the first `/`; `None` without the `agent:` prefix) and `agent_prefix` (`agent:<host>/<session>/`, the prefix of one session's ids); `session_here`, the herdr session the environment puts us in. A leaf: pure fns that use no crate module. |
| `src/state/cards.rs` | The operator's cards in the coordinator's conversation (#2173): the `CARD` tell and the mark that each was shown. |
| `src/state/batches.rs` | The reducer's batch merges: opens one, gives each later step to `batch.rs`, and keeps each repository's last 10 ended ones. |
| `src/hub/said.rs` | `said.kept` (#2509): the text kept apart from the event, `GET /said`, `POST /said/forget` and who may. |
| `src/mask.rs` | Passwords and tokens taken out of a text before it is kept (#2509). |
| `src/state/asks.rs` | The reducer's asks: an ask's state and transition table (a held answer and its Undo too), its wire maps, `may_withdraw`, and the lead-level inbox. |
| `src/state/episodes.rs` | The reducer's episodes, each with its transition table: an agent's stop and signals, the coordinator rotation, the stall and never-started ladders, hot and hung process reports; and limits: the reset a limit line names (`retry_in`), when a limit stop lifts (`reset_of`), whether a limit holds an agent (`limited`). |
| `src/state/gates.rs` | The reducer's release gate runs (#1167): one state per run, its transition table and its lanes. |
| `src/state/goals.rs` | The reducer's goals (#2130): the tables of a goal's phase, its lead and an asked change, its versions, who may change the words, `task.goal` and `task.looked`, and what other contexts tell goals (`goals_hear`). |
| `src/state/goals/course.rs` | A goal's stages (#3035): the table from the interview to the work, a round of questions, and what may not start before the person's yes (`State::goal_locked`). |
| `src/state/goals/marks.rs` | What is worked out about goals: a task's place in the numbers, what waits for the person, tasks not looked at, and the marks (nobody, gone, does not move, a lead with no goal). |
| `src/state/goals/order.rs` | The order of goals and of a goal's tasks (#2576): the moves, what the person placed, what leaves an order. |
| `src/state/decisions.rs` | The decisions of a log (#2130), a `Book` folded beside `State` and not kept in it: answered questions and notes, their two tables, and which decision holds. |
| `src/state/decisions/search.rs` | The word search of the book (#2509), for `decisions` and `ask`'s look-back, and when two questions are the same one. |
| `src/state/repeats.rs` | A question asked again (#2509): a card the task had within the hour, an answer that says only "already decided", and the follow-up after one. |
| `src/state/jobs.rs` | The reducer's jobs (#1412): long work a host detached from itself, its transition table, and which finished ones are dropped. |
| `src/state/leads.rs` | The reducer's standing leads (#1265): one slot per declared lead (holder, last starts, phase) and its transition table, `LeadPhase::next`, moved by declarations, the host's starts, the holder's up and down, handoffs, renames, `retire --replace-lead` with its result, and `lead.stopped`; and which up lead already leads a repository (`other_lead`). |
| `src/state/proposals.rs` | The reducer's proposals (#2823): what was proposed, its transition table and what came of it. |
| `src/decide.rs` | Who decides what (#2823): the one table behind `ask`'s refusals, the words at the end of a turn and the chat's closing rules. |
| `src/state/load.rs` | What waits on each lead (#2009): a direct report's `READY`, `PLAN`, question, blocker or card until a reply settles it (`GO`, `CHANGES`, `ANSWER`, `MERGED`, the lead's verdict, a merge, a closed card; a verdict or a merge finds it by the implementer or by the `ref`), without the time the report worked; what waits on the operator is left out. And the areas each lead's trees change. |
| `src/state/given.rs` | What came of a task given on the board (#1535): the agents linked to it by the `ref` of a `GO` or by a new agent's spawn, their tasks, and the outcome. |
| `src/state/giveups.rs` | The reducer's give-ups asked through the hub (#1830): each `giveup.requested` and the one answer of the host it names. |
| `src/state/mail.rs` | The reducer's read model of tells: doorbells, dead letters, escalations, the tell and report digests, where a tell is raised, the broadcast loop window (`LOOP_WINDOW`). |
| `src/state/agreed.rs` | Which card asks the operator's yes to work, and the issues agreed so far (#3172). |
| `src/state/merge_card.rs` | Which card asks the operator's yes to a merge, to which pull requests and heads, and which answer is that yes (#2898): one rule for the merge, the hub and `ask`. |
| `src/state/chase.rs` | The tables of a tell that waits for an answer: how far it got (`TellPhase`) and how far the reminding got (`Chase`), used by the next two. |
| `src/state/closing.rs` | The reducer's closing words of a lead (#3004): the `DONE`, `MERGED` and `INFO` that hold no finished agent once read, and the tell before them that still does. |
| `src/state/owed.rs` | The reducer's questions between agents (#2967): what answers one, which reminders are due, and what `tell` says of the open ones. |
| `src/state/peers.rs` | The reducer's tells across hubs (#2570): who asked whom, and which records are dropped. |
| `src/state/prompts.rs` | The reducer's clock of an agent at its program's prompts (#2891): since its first question, over the gaps in which nothing got done, and the messages no ring brings again. |
| `src/state/org.rs` | The reducer's org chart and renames: lead chains, the root and the coordinator role, where a report or an outcome goes, the fleet tree, and `agent.renamed` with its aliases. |
| `src/state/pr.rs` | The reducer's pull requests: `pr.state` observations, the fold of each PR's lifecycle (`apply_pr_lifecycle`), the implementer, reviewer and verdict checks, the PR and sha a tell names (`pr_of`, `sha_of`), and what a reviewer spawn's `why` carries (`made`, `made_parts`, `task_of`). |
| `src/state/proofs.rs` | The reducer's process proofs: the queries and writers of orphan proofs, keeps and service claims over `proof.rs`'s machine, and the keep that covers a process. |
| `src/state/retire.rs` | The reducer's worktrees: who works in a tree (`workers`), who holds it (`held_by_another`, `TreeHolder`), and which tree a closed pane retires (`retire_target`, `retire_block`). |
| `src/prices.rs`, `src/prices.toml` | What token counts cost at list price (#1721): the dated table, a machine's own rows over it, and why a figure is not the whole. Money is worked out where it is shown, never kept. |
| `src/state/tokens.rs` | The reducer's token counts (#1721): `State.tokens`, one entry per day, agent, task and host, the larger count kept, the newest 90 days. |
| `src/state/tools.rs` | What each up agent was started with and without (`agent.tools`, #3377): `State.tools`, names only. |
| `src/state/untaken.rs` | A merge asked of a host that says nothing of it (#1388): what the hub counts as it answers `/state`, and the words for it. No fold reads it. |
| `src/state/restarts.rs` | The reducer's restarts: each `restart.requested`, who may ask it, and its one result. |
| `src/state/spawns.rs` | The reducer's spawns: a spawn request's phase and transition table, early answers, the queue, handoff targets and replacements, the worktree a spawn assigns, an agent started by hand and adopted. |
| `src/state/reads_back_tests.rs` | The guard that every shape `State` can hold, made from its schema, is written and read back equal (#2923). |
| `src/state/succession.rs` | A successor takes its predecessor's name (`agent.renamed` rule `succeed`): the hub's check, the fold, and the one place that says which agent an id or a short name means now (`State::current`, `State::agents_named`). |
| `src/state/tasks.rs` | The reducer's tasks: a task's phase and its ownership transition table, the legacy wire, who may write a task, blockers, the release of a gone owner's tasks, and the GitHub record a task names (`record_of`, `names_record`). |
| `src/pr_lifecycle.rs` | The canonical per-PR lifecycle and its transition table: READY evidence, independent review, verdict, merge, terminal end. |
| `src/program.rs` | The agent programs the fleet knows (#1823): `Program`, what is true of one (its names, whether `init` offers it, whether it queues typed input, what proves a compaction, its cache directory, the limit that ends its turn, how its screen is read, how it is started, where its quota is read, which of its command lines are no session), with no default, and the lists made of them. `src/program/<kind>.rs`: one program each, where a file cannot say it. `src/program/file.rs`: a program as a file, `programs/<kind>.toml`, shipped or in this machine's config folder; the list of all programs, and why a file was refused. `src/program/screen.rs`: what the programs' screens share, and one function per question the fleet asks a screen (blocked at start, state, input box, typed text, notices), which asks the program's own file. Pure. `src/program/start.rs`: the same for the start: whose settings the fleet replaces, what must show before the brief, the arguments of a start, a resume and a coordinator. `src/program/account.rs`: the same for its account: where its quota is read (`Quota`), when that holds a spawn (`Gate`), which provider a profile is pointed at, whose session files it leaves. `src/program/codex/guard.rs`: codex's guard for one run, and the question to codex before the start whether it takes it. `src/program/template.rs`: the file to copy for a new program; its answers are those of an unknown kind, and only tests compile it. |
| `src/scan_held.rs` | #2399: the worktrees that hold this host's scan time still, kept by its scan (`scan-held.json` in the data dir) and named by `doctor` there. |
| `src/update_restart.rs`, `src/host/behind_restart.rs` | #1968: whether an agent that is behind would be restarted, and why not: idle and untyped an hour, the version installed 4 h, what `restart` itself refuses, one at a time. A dry line so far, in the host log and `doctor` (`restart-dry.json` in the data dir). |
| `src/behind.rs` | Whether an agent's program runs an older version than the one installed for it (#1968): which paths tell a version is `Program::version_of`, the process's executable and `PATH` are asked of the platform, the agent is found by its herdr pane. The host's scan puts it on each `agent.usage`; `doctor` asks it for its own machine. |
| `src/guards.rs` | Whether the guard of each claude running here can be found, asked by the host's scan and `doctor`. |
| `src/state/ci.rs` | How long each repository's checks take, from the `ci` of its `pr.state`s, and whether they got slower (#2012): the last 10 heads against the 100 before, a baseline that stands while it is slow. `doctor` says it (`slow-ci`). |
| `src/proof.rs` | The process-attempt proof state machine: orphan proof, report-only visibility, keep and service claims, and the one kill-permission check. |
| `src/store.rs` | The append-only SQLite log. |
| `src/checkpoint.rs` | The folded state of the hub, or of a host (`checkpoint/host.rs`, #3019), saved beside its log, so a start folds only the events after it (#1374). |
| `src/held_checkout.rs` | What keeps a connected checkout behind its default branch (#3062): the processes in it, an idle shell left out, and the record of the hold for the notice and `doctor`. |
| `src/host_start.rs` | How long a host's last start took and in which part, for `doctor` (#3019). |
| `src/tell.rs` | A tell's two state machines: in the fold, and on its recipient's host. |
| `src/service_unit.rs` | The systemd user units of `setup --service`: their names and folder, and whether tmux's unit is on its way or down while its server does not answer. |
| `src/scratch_files.rs` | What keeps an agent's scratch folder (#3235): the one rule for a `keep`. Reads only; std only, below its callers. |
| `src/seat.rs` | The coordinator's seat (#2227): the data-dir file that says it sits in a T3 Code chat, the states of the move and their one table, and whether the fleet may start a coordinator itself. |
| `src/ended/unproved.rs` | The data-dir list of earlier coordinators whose end is not proved (#2409): no second one is started while one may still run; `coordinator forget` is a person's way out. |
| `src/seat_move.rs` | What the host does next with a coordinator's move, a pure function of the facts; the move's notes and its log. |
| `src/host/force.rs` | The forced handover of a lead (#2506): what only this machine knows forbids it, and the pass. |
| `src/host/seat_move.rs` | The host's side of the move: reads the facts, ends the old coordinator, starts the chat, or starts the coordinator where it was. |
| `src/shipped.rs`, `docs/shipped/` | The program's own `brief.md` and `coordinator.md`, and when a machine's copy is behind (#1469). Change either text and two tests ask for its line in the history and its passages (first made by `scripts/shipped-passages.py`). |
| `src/shipped/take.rs`, `src/cli/rules.rs` | `agent-fleet rules --take` and `--undo` (#2823): what of an edited copy is the person's, the move to `rules.md` and the way back; and the command's words. |
| `src/hub.rs` | The hub: sequencer, HTTP, SSE, tokens, following a replaced binary. |
| `src/hub/commit.rs` | One commit for all that waits (#2649): the writes are held in `store`'s list and a thread commits them outside the hub's lock; what a write request waits for, and what a failed commit takes back. |
| `src/hub/board_fields.rs`, `web/test/boardFields.txt` | What `/board` leaves out of the state because no page reads it, and the list of the keys that go out (#2405). |
| `src/hub/delta.rs` | `/board?since=` (#3117): which entries of the board changed since the one the asker holds, and when only the whole board will do. |
| `src/hub/differs.rs` | `POST /board/differs` (#3117): a page says which entries of the board it merged are not the hub's (`web/src/delta.ts`); the log line, and the hub's one tell to the coordinator. |
| `src/hub/wait.rs` | The `/board` requests kept until there is news (#1534): what wakes them, how many, how often the board is built for them. |
| `src/hub/chats.rs` | The board's part of work handed in from a chat (#2192): `given.chats` (the tasks, the answers chats gave) and `/board/retake`, "This was not me". |
| `src/hub/goals.rs` | What the board shows of goals (#2130): `board.goals` and one goal's page, in the types of `web/src/goals.ts`. It orders and words what `src/state/goals/marks.rs` counts. |
| `src/hub/goals/press.rs` | The presses of that page, `POST /board/goals`, and the held "Not a goal". |
| `src/hub/goals/order.rs` | The view "In order" of that board (#2576): the goals as the queues take them, what nobody has begun in each, and which arrows a goal has. |
| `src/hub/goals/proposals.rs` | The work agents propose in a project, `GET /board/goals/proposals` (#2823). |
| `src/cli/ended.rs` | `task done`: the end of a task and what its open issue still needs, `--all`, `--rest`, `--given-up` (#3172). |
| `src/cli/due.rs` | A task's due time: `task due`, `task add --due` (#2656). |
| `src/cli/goals.rs` | `agent-fleet goal` and `--goal`: each event is folded first and written only if the fold takes it. `goals/interview.rs` reads a goal's rounds and summaries from the log. |
| `src/hub/say.rs` | What the person writes about a task or under a report (#3251), or to the lead on a goal's page (#2918): `/board/say`, whom it goes to, the goal's talk read from the log, and the card a report speaks of. |
| `src/hub/owed.rs` | Writes the reminders of questions nobody answered (#2967). |
| `src/hub/peers.rs` | The link between two hubs (#2570): dialing and accepting it, sending a tell, what the far hub may make this one write, receipts and the reminder. |
| `src/hub/panes.rs` | The board's panes as terminals (#1397): who is shown (`seats`), the WebSocket's token and `Origin` checks, which multiplexer a seat's pane is in, and each socket's input, refused once the agent left its pane. |
| `src/hub/panes/remote.rs` | A view of a pane on another machine (#2500): a host's two sockets, the view's table, and the relay, which passes input only on a view whose host said it types. |
| `src/hub/link.rs` | The one-time codes that sign a browser in to the board (#2170): the codes held, `/ui/code` and `/ui/sign-in` (docs/PROTOCOL.md, The board). |
| `src/hub/unread.rs` | A refusal given before the request's body is read (#2546): the rest of the body is dropped first, within a limit of bytes and of time. |
| `src/hub/phones.rs` | The phones' port (#1853): its own listener, the Noise XK handshake, the carried stream and its limits (docs/PROTOCOL.md, Phones). `src/hub/phones/store.rs`: the hub's key, the paired devices and the pairing code with its transition table. `src/hub/phones/routes.rs`: the routes a paired phone has, and the operator's `/phones/*`. |
| `src/client.rs` | Hub client, spool, SSE follower, data directories. |
| `src/hub_file.rs` | The file `hub` where the hub is on another machine: a host writes it, `doctor` names an old one (#3016). |
| `src/host.rs` | The host agent: config, replica, the scan (`scan_once` and its steps, called in order); starts the presence and delivery loops. |
| `src/host_loops.rs` | What `agent-fleet host` runs: the host's own loops, and beside them those built on the host: `watch`, `update`, `tick`, and `requests_loop`, which every 5 s lets each context serve what was asked of this host. |
| `src/quiet.rs` | How long a finished agent's pane has stood still: the clock the `task.ended` retire asks. And what was seen of a person's keys at the window of an agent at a prompt. |
| `src/hostseal.rs` | The host's token kept from its agents on Linux (#547): `host-install`, the root launcher `host-launch` (token into a possessor-only session keyring, drop to the user, exec), and the host's one-time `adopt`. |
| `src/host/typing.rs` | Who may type into a pane now (#2714): the typing lock, in memory and on `typing.flock`, and the mark on a pane whose agent is being briefed. |
| `src/host/delivery.rs` | The host's tell delivery: the delivery loop and each tell's ring, the rings kept across a restart (`unseen-rings.json`), the pane mailbox and `hook mail`, retransmits (`MAX_RINGS`, `retransmit_after`), dead-letter ids, the doorbell text. |
| `src/host/late.rs` | Events the hub has and this host holds as refused: how they come back, and which letters then ring for nothing |
| `src/host/disk.rs` | The host's disk breakdown: the roots it measures (worktrees and declared caches, never the rest of home, never a root on another mount than home), `dust` over them within one budget (`DUST_TIMEOUT`), the order roots are measured in, and the split of cache use into each agent's own dirs; and the disk sweep: `sweep_once` (attribution; a sweep when asked, daily, or short on disk), the job it runs off the scan loop (`run_sweep`, `SweepJob`, `SweepDone`), a repo's own `[sweep] clean` (`run_repo_cleans`), and what it keeps between scans (`Sweeps`). |
| `src/host/failures.rs` | What stands behind the host's three failure counts: the one function that counts a failed ring, herdr call or write and lists it in `HostStats.recent` (the last 10, one for each kind and subject), and the recovery of an entry. |
| `src/host/handover.rs` | The socket `hand-over` asks on: who asks, by the connection's process and the pane it runs under. |
| `src/host/presence.rs` | The host's presence: each herdr pane's agent coming up (`agent_up`, a birth or a resume), listed, back at its shell (and its lead told), adopted, renamed (`RENAME_RETRY`) and going down, with its hand-over; the sessions each agent ran (`sessions.json`); and the inventory, the pane watch, `observe` and the presence loop that feed them. |
| `src/host/quota.rs` | The host's quota: each program's usage read on the quota tick (`QUOTA_EVERY`) from where its own file says (`Account::quota`: the newest file it writes, renewed by a run of it (devin), or a probe run off the loop (agy), keeping a killed probe's partial output); the balance of each key; each profile's Claude account, `claude_account_sources`; each published when it changed (`Quotas`); and the coordinator's rotation on the same tick (`rotate_once`: the nudge, a dead child's finish, a failure the record never heard). |
| `src/host/ran.rs` | The multiplexer server each agent was last seen running under (`ran-under.json`): a pane back at its shell under another server is a lost agent (#2215). |
| `src/host/comeback.rs` | #2215: who was up under the multiplexer's server and what each held (`mux-up.json`); the list of those to come back when another one answers (`return.json`) and what is logged of it. |
| `src/host/comeback/start.rs` | #2215: the host starts those of the list itself, one after the other, behind `[comeback] start` (off by default): the search for a session that already runs, the start, what an agent gets back, and who hears of one not brought back. |
| `src/host/vacancy.rs` | #3163: while no coordinator runs, the look each minute whether one may start, and the start in a workspace of its own. |
| `src/host/vacancy/card.rs` | #3163: the operator's one card while this host's coordinator is gone, in whatever way. |
| `src/host/starts.rs` | The host's side of the start record: kept right on each scan, its session proved as soon as it is seen (#2215), and made for an agent already up that is proved the fleet's. |
| `src/host/guards.rs` | The host's word about a claude whose guard is gone: one tell per lead, or a card. |
| `src/host/restart.rs` | The host's side of `agent-fleet restart`: the runs (`restarts.json`), the wait for the turn's end, the refusals, `/exit`, the resume, the proof, and the pane held meanwhile (`restart_holds`). |
| `src/host/restart/right.rs` | #2215: putting a bare program right after a loss: the proof, the wait for rest, the shell set up again, the starts. |
| `src/host/tokens.rs` | The host's token counts loop (#1721): once a minute it reads what is new in this machine's claude transcripts and Codex rollout files and writes the `tokens.used` totals that changed. |
| `src/host/gate_green.rs` | The root host's pass that ends a red gate's root-cause task once the same gate is green at its commit or a descendant, and tells the owner of a taken one (#3030). |
| `src/host/orphans.rs` | The root host's pass that puts the `working` task of an owner gone for good back to `submitted` (#2576). |
| `src/host/panes.rs` | This machine's panes read on the hub's board (#2500): dials the hub, proves seat, life and pane, sends the screen, and types where the owner said so, asking at each write. |
| `src/host/succession.rs` | The host's side of a succession: the old pane leaves the name, the event, the name put back when the hub refuses, and one a dead host left half done. |
| `src/host/retire.rs` | The host's side of retiring a tree: who claims a tree (a spawn, a marker, a name), the ground a process may stand in (`Ground`), a retire's own claim (`claim_tree`, `LiveRetire`) and its end, the recovery of a retire nothing runs, a closed pane's retire, the dead-tree retire (`retire_dead`, `retire_tree`, `kept_patches`) and its per-lead report, and the reap of a retired agent's extra trees and clones (`reap_extras`, `CloneScan`). |
| `src/mux.rs` | The multiplexer port: `Mux` (herdr's socket, Orca, tmux or T3 Code), the pane model the Orca and tmux sides share, and the shared poller (`feed`) for their events. |
| `src/mux/herdr.rs` | The herdr side of the port: the socket transport, `herdr_call` and the subscribe every multiplexer answers, `NotTaken` and `mux_gone`. |
| `src/mux/joined.rs` | The agents' multiplexer and the coordinator's seat behind one port (#2227): the chat is one more pane, only read, and never gone because T3 Code does not answer; the taken chats are more. |
| `src/mux/taken.rs` | Chats taken in from T3 Code (#2193): their own file in the data dir, and each as a pane that is listed and never changed or read. |
| `src/mux/orca.rs` | The Orca side of the port: herdr's RPC vocabulary answered through Orca's CLI. |
| `src/mux/view.rs` | One pane for the board's Panes tab: occupant check, size, output stream, typing, history and the held size. herdr's half is `src/mux/herdr/view.rs` (`terminal session observe` and `control`), tmux's `src/mux/tmux/view.rs` (a control mode client nothing is written to, paste buffers, `resize-window`), Orca's `src/mux/orca/view.rs` (the screen read once a second). No process they hold stays the hub's child. |
| `src/peers.rs` | What two hubs share (#2570): the peer files, the kinds that cross and the frames of the link. |
| `src/pane_input.rs` | What a browser types into a pane and how it is written, for the hub's own panes and a host's: the messages, the one typing task, the composer's paste and Enter. The caller's `Gate` is asked before each write. |
| `src/pane_failures.rs` | The typing calls that failed, for the log of the hub and the host (#2879): how each failed and how often, never what was typed. |
| `src/pane_keeper.rs` | Types for one page's name into one pane (#2879): runs the tables of `pane_writer.rs`, lives on between two sockets of the page, and says the last word when the program ends in order. |
| `src/pane_writer.rs` | What a machine remembers of a page that types into one of its panes (#2879): the tables of its writer and of its socket, so that a page can send again what has no answer and nothing is typed twice. |
| `src/cli/panes.rs` | `panes on\|off` and `panes typing on\|off`: turning on is a person's. |
| `src/remote_pane.rs` | What the hub and a host share for a pane on another machine: `panes.toml`, the pane token, finding a pane by its id. |
| `src/mux/t3code.rs` | The T3 Code side of the port: herdr's vocabulary answered through T3 Code's MCP endpoint (a pane is a thread), and the ledger of the threads the fleet launched, the only proof one is its own. Research: [docs/mux-t3code.md](docs/mux-t3code.md). |
| `src/mux/tmux.rs` | The tmux side of the port: herdr's RPC vocabulary answered through the `tmux` CLI on the fleet's own server. |
| `src/pane.rs` | The host's state of each herdr pane, its transition table, and the one ordered writer. |
| `src/restart.rs` | A restart's parts with no I/O: its phases and transition table, the arguments a session is resumed with. |
| `src/comeback.rs` | #2215: who comes back after the multiplexer's server ended, how and in what order: one table over what is known of each agent; no I/O. |
| `src/returns.rs` | #2215: where each agent stands on its way back: one state per agent, the one table of moves, the list made anew after another crash; no I/O. |
| `src/right.rs` | #2215: where one bare program's recovery is (its stages and table) and the arguments it is started with again; no I/O. |
| `src/presence.rs` | An agent's presence (up or away) and its transition table, and its incarnation's `Life` (the one liveness answer callers match on). |
| `src/daemon_log.rs` | The hub's and the host's own log file: fd 1 and 2 on it, the thread that shows new lines on the old output, the one that keeps it at its limit, and the hand-back before an exec. |
| `src/short_cmd.rs` | A command line as the log and the board may have it: the program and its subcommand, the one way a writer makes one. |
| `src/said.rs` | The program's own `eprintln!`: one that loses a line it cannot write, where std's panics. |
| `src/scan.rs` | Processes on this machine: sampling, the process table, strays and orphans. |
| `src/scan/leftbehind.rs` | What a gone agent left running: its origin from the environment, scratch or a remembered worktree, and whether the fleet may stop it. |
| `src/scan/worktrees.rs` | The git worktrees on this machine: discovery, the spawn mark, each tree's state. |
| `src/scan/mux.rs` | Session multiplexers: which process is one, by every name it takes, and the socket a tmux process talks on. |
| `src/scan/locks.rs` | Lock directories (`host --lock`): holder and waiter seats, their diff, a dead owner's orphans. |
| `src/held.rs` | A run held by host load (#246): the `held` scope marker on a lock seat, the 5 min threshold, and the coordinator tell text naming the busiest worktrees. |
| `src/cmdline.rs` | Command lines: a word quoted for a shell, a line cut for a notice, the end of an output (`tail`), a word found in a text, the path of this program to start it again, the commit it was built from. |
| `src/lock.rs` | File locks between programs of this machine: taken at once, within a time limit, or waited for. |
| `src/forge/github.rs` | GitHub's answers: the only way a `gh` command is made (`command`, refused for a repository that is not on GitHub), and how one is run where the caller has no time limit of its own: one of 60 s. `tests/forge_gate.rs` counts who still asks it past `src/forge.rs`. |
| `src/forge/onedev.rs` | A OneDev server over its REST API: the reads (`onedev/pulls.rs`: one pull request), and in `onedev/writes.rs` a pull request and a comment; the token from its file, to that server alone. Its tests answer as a real server did. |
| `src/forge/gitlab.rs` | A GitLab server over its REST API: the list, one merge request (`gitlab/pulls.rs`) and in `gitlab/writes.rs` a merge request and a comment; the token from its file, to that server alone. |
| `src/merge/server.rs` | The merge on a server of the settings: the preview commit, its checks, the one push. |
| `src/forge/remote.rs` | The server a repository's entry names, of either kind: what a caller asks of either. |
| `src/forge/server.rs` | What the servers asked over REST share: where the `url` may point, how the token is read and sent. |
| `src/forge/open.rs` | Pull requests and their checks, as every forge's answer is read into. |
| `src/forge/reads.rs` | What a merge asks a forge before it writes (`Via`: the program and its time limit); GitHub's answers are in `src/forge/github/reads.rs`, its `gh` with exit codes and a 404 in `src/forge/github/answer.rs`. |
| `src/forge/writes.rs` | What a merge writes to a forge, each read back when it failed; GitHub's side is `src/forge/github/writes.rs`. |
| `src/forge.rs` | Which forge a repository is on: `[forge."owner/repo"]`, else its checkout's `origin`. `for_proof` before a delete, `to_ask` for every other call. And what a forge is asked (issues, pull requests), answered in `src/forge/`. |
| `src/tree_hook.rs` | The guard hook the fleet writes into an agent's tree (Grok, Antigravity): a file of someone else's is never overwritten, it stays out of git, and the program it starts is one the agent cannot write. |
| `src/hidden.rs` | Changes `git status` does not show because git was told not to look at the file, read before a tree goes. |
| `src/git.rs` | How the fleet starts `git` on a repository it names: which of the caller's variables reach it, and no optional lock. |
| `src/heavy.rs` | The machine-wide heavy-job queue (`run --heavy`): the `[heavy]` config, the ticket and running-mark lock-dir layout, and the flock-guarded admission rule (memory and swap floor, load, spacing). |
| `src/scan/open_files.rs` | What a process has open or stands in: the `lsof` or `/proc` probe, the wait for a tree to come free, each process's cwd. |
| `src/scan/stop.rs` | Stopping a proved process attempt or a recorded group, refused for a protected pid. |
| `src/scan/attribution.rs` | Whose a process is: job and pane marks, the agents and panes they name, attribution of strays and of a retiring agent's leftovers. |
| `src/broadcast.rs` | `broadcast`: audience resolution, the role gate, the forward to a lead, the same-text loop guard, lock-grant notices. |
| `src/hog.rs` | Process-group CPU hogs: sampling, ownership, the three-sample watch. |
| `src/watch.rs` | The watch tick: classifies agent-started processes as working, waiting, idle, hung or orphan. |
| `src/writers.rs` | `WRITERS_ON`, the one switch over what would write something new of #2823 (links, rules, a merge mode): off until every hub and host reads it. The board learns it from the hub. |
| `src/adopt.rs` | `adopt`: re-register a live herdr pane as a named agent (pure plan check; the host's tick that registers it). |
| `src/idle.rs` | `[idle]`: rings a lead about an idle, held or hand-started agent; retires a finished one. The host's `idle`, `still_waiting` and `tell_unblocked` passes. |
| `src/work_ended.rs` | What ends the work of an agent for the cleanup and its lead's `retire`: a task, its own merged PR, or a task that is another's now |
| `src/release_wait.rs` | #3185: whether an agent may go while its own pull request stays open, as far as the state shows it, and which open tasks link a pull request. |
| `src/slow.rs` | `[slow]`: rings `SLOW` when an open task outlives its expected duration. The host's `slow` pass. |
| `src/ci_mark.rs` | #1563: fixed marks beside the moving one of `ci_time`, from a repository's `.agent-fleet/ci.toml` (a file of its own: an older binary would refuse a new key of `fleet.toml`). The coordinator tick times a PR's checks and jobs of the default branch against them and reads the Rust cache's warning; each is told once to who is up (lead of CI, the named one, the repository's lead, the last named), again only after it was back under. What was told is kept in `ci-mark.json` of that host. |
| `src/ci_time.rs` | #2012: the coordinator tick reads how long each all-green head's checks took into its `pr.state`, with the required names kept a day in `ci-required.json`, and owes the CI lead the tell when they got slower. |
| `src/chores.rs` | `[chores]`: nudges for a stuck agent, the spawn queue, the sweep command. |
| `src/stuck.rs` | Why a stuck agent is stuck, read off its screen (and, for agy and devin, off the program's own log: `agy_logs`, `devin_logs`), and the once-per-episode actions. The host's `stuck` pass (stall pushes and escalations, worn-out and lead handoffs) and its never-started pass `handoffs`. |
| `src/standing.rs` | The host's pass over its fleet.toml `[leads]` (#1265): declare the set, start a missing lead, stop one that keeps going down, tell the root; `doctor`'s `lead` findings. Tests in `src/standing/tests.rs`. |
| `src/stall.rs` | One up agent's folded stall push/escalation ladder (`Classified -> Pushed -> Escalated`) and never-started lifecycle (`Waiting -> QuotaTold | RequesterTold | LeadTold -> Reported`, or `Started`), keyed by full agent id and session; the breaker of a profile whose agents never start (`Closed -> Open -> Probing`), keyed `host:profile`. |
| `src/cache.rs` | Legacy agent-named cache dirs under `~/.cache`: spawn-proof attribution, sizing and removal only when no process has one open. |
| `src/red_main/filters.rs` | #2254: a workflow file's `paths` filters, read strictly, so that a red one holds only what it can concern; and the time limit of a step (#3173). |
| `src/red_main/gone.rs` | #2586: a red or red night whose workflow is gone or disabled by hand is taken back once; asked of GitHub only while the notice is open. |
| `src/red_main/lost.rs` | #2713: a job whose machine GitHub lost or never gave, proved by its annotation: no red, and one re-run of the newest run's job. |
| `src/red_main/mend.rs` | #2775: the states of a red whose failed jobs are all Mac ones; a merged mend with Linux green lets merges go on until the Mac says. |
| `src/red_main/silent.rs` | #3173: a running job whose machine is gone, noticed by a step past its own limit and told once for each attempt. |
| `src/red_main/usual.rs` | #3173: how long a job of the default branch usually runs and waits for a machine, from its last green runs. `usual/slow.rs`: the word for a job that takes twice that in a step with no limit. `usual/waits.rs`: the one word for all jobs that wait long for one kind of machine, and its end. |
| `src/red_main/silent/again.rs` | #3173: ends a run in which only that job is left and starts the job again, once for each job and head: who may, the stages and their table, the file they are kept in. |
| `src/red_main/night.rs` | #2254: the scheduled runs of a gated repository's default branch; a red or three silent nights are told to the leads once and hold no merge. |
| `src/sweep.rs` | Disk cleanup inside the host: extra worktrees attributed per agent (`agent-trees.json` — a cwd sighting, or a linked tree named for the agent alone and made while it was up, which gets the spawn marker), the reap at retire, the orphan sweep under disk pressure and daily, the idle-tree pass's git proofs and removal (the rule is `worktree::idle_tree`), per-agent cargo targets, stale `*-target` caches under disk pressure (`[sweep]`), a connected repo's own `[sweep] clean` from its committed fleet.toml, the retire of a dead agent's own worktree (`[sweep] dead_tree_after`), `uv cache prune`, and the floor pass (#577): under the disk floor, regenerable data goes oldest first with no grace, and one decision card names what is left. |
| `src/sweep/fetch_left.rs` | The files a cut-off fetch leaves in a connected repository's `objects/pack` (#2650): removed by name once old and open in no process. |
| `src/sweep/gone.rs` | What the `/tmp` pass removed, by name, in a file of the host's data dir (#3133): written before an entry goes, its bounds, and what is said of a repository's remote. |
| `src/sweep/handover.rs` | The proofs for a folder a living agent hands over (#2473), and its removal. |
| `src/sweep/copies.rs` | The proof that a plain copy of a connected repository in a scratchpad (no `.git`) holds nothing a pushed commit does not (#1956). |
| `src/sweep/rest.rs` | The rest of a `/tmp` removal that stopped half way (#3152): the list of what was in it, and the only proof by which a later pass finishes it. |
| `src/sweep/proof.rs` | The proof that a repository an agent leaves behind holds nothing its connected checkout or remote does not (#2567): the scratch dirs moved aside, what a retire and doctor say of them. |
| `src/sweep/deletions.rs` | The proof that a worktree with only deleted tracked files and untracked ignored directories holds nothing to lose, and what makes it clean again for removal (#2348). |
| `src/merge/gate_trees.rs` | The removal of a gate script's own `merge-gate.XXXXXX` checkouts that nothing uses (#2348). |
| `src/sweep/images.rs` | The disk sweep's removal of old untagged Docker images a build left (#2473): the proof for each, and what stays is reported with its size. |
| `src/sweep/keep.rs` | Why a sweep keeps something, as a value: its class (who hears of it), the reason its dedupe key names, and the text. |
| `src/tree.rs` | Who owns a worktree (`owners`), and its ownership as one explicit state: `Tree`, the transition table `next` (refuses unlisted moves and late results), pure. The host's dead-tree retire and kill scan, and `dev clean`, ask it. |
| `src/lockowner.rs` | Whose git lock a worktree carries (#2965): a person's, the fleet's own, git's unfinished one, a program's that runs or is gone, or unknown. |
| `src/treelock.rs` | The fleet's git lock on a worktree an agent has (#1544): the host scan puts it on and takes off a gone agent's where no removal would, every removal of the fleet's lifts it after its proofs (`lift`, back on if the tree stays). |
| `src/top.rs` | `top`: this host's process table by owner and kind (agent CLI, MCP server by name, browser, dev server, tests, build, other), resident memory summed; unowned processes last. Read locally, nothing on the wire (#245). |
| `src/standin.rs` | A test stand-in (#1801): whether a tmux tree in an agent's own scratch is proven that agent's, so `kill` and `retire` may end what goes by an agent's name; read from the processes, again before each signal. Linux only. |
| `src/tempscan.rs` | `doctor`'s temp-dir report (#1179): folders in the temp roots over a limit, with size, proven owner and whether it is up. Report only. |
| `src/starts.rs` | The record of how each agent was started (#2215): one file per agent in the data dir, its readers' three answers, its move on a rename and its removal. No secret in it. |
| `src/tmpdir.rs` | The per-agent scratch dir outside any checkout (`<cache dir>/agent-fleet/tmp/<session>/<name>`): TMPDIR export line, removal (folders this user locked inside too), size. |
| `src/tmpdir/repos.rs` | The repositories in a scratch dir, read from their config alone, and the move aside of a dir holding one that could be somebody's work (#2567). |
| `src/tokens.rs` | The token ledger (#1721), `tokens.db` in the host's data dir: which session and tasks each agent had, one row per answer, the incremental reading of transcripts, the totals due, and the count before a claude folder is removed. `src/tokens/codex.rs` reads Codex's files, `src/tokens/billing.rs` keeps and sums what a price needs. |
| `src/sweep/scratchpad.rs` | The disk sweep's pass over ended Claude sessions' scratchpads (#1402): who owns one, and the proof that nothing in it is unique work. |
| `src/sweep/leftover.rs` | The scratch folders no other pass takes (#2288): every condition for one to go, the private list of what keeps each, and the removal a machine's `[sweep]` turns on. |
| `src/sweep/tmp.rs` | The disk sweep's pass over old leftovers directly under `/tmp` and, on Linux, `$TMPDIR` (#1477), and when a tmpfs is pressure. |
| `src/devin.rs` | Devin's leftovers: the sessions a retire deletes, the sweep's retry of one that failed, the database it compacts while no Devin runs, and the old installed versions it removes. |
| `src/transcripts.rs` | Claude Code transcript leftovers (`[retire] transcripts`): path-to-folder-name encoding, config-dir resolution, the folders a retire takes and the sweep's dead-folder pass. |
| `src/born.rs` | The record a worktree gets at birth: the spawn mark and how the tree came to be, written by spawn and by the PostToolUse hook for a tree an agent made itself. |
| `src/signal.rs` | `hook signal`: harness hook events become `agent.signal`; `log` writes another hook's event as the hooked agent. |
| `src/signal/card.rs` | The card check of `hook signal` on `Stop`: a coordinator or a lead whose last message leaves the operator a step with no card is refused the end of the turn, once (#1538, #2565). `fixtures/` holds the turns its tests read. |
| `src/signal/card/steps.rs` | What in a message is a step left to the operator: a question, a `! <command>`, a request to act, an item of what waits for them; from the words, English and Russian. |
| `src/connected.rs` | Whether a worktree is the fleet's to act on by itself (#3060): its repository is connected, or the fleet or its agent made it. Every pass over the scanned repositories asks it. |
| `src/since.rs` | Since when this machine has a fleet (#2968): the file `fleet-since.json`, its states and table, who writes it before what, and `older`, which every removal of a worktree and every stop asks (`tests/before_fleet.rs`). `src/host/unsure.rs`: the one card when it cannot be read. `src/cli/onboard/still.rs`: which instances still count after `setup --remove`. |
| `src/scratch_host.rs` | When a host is a scratch host (its data dir is disposable) and which multiplexers it refuses (#1559). |
| `src/shown.rs` | The tells `hook unread` printed and nothing proves shown yet (#1270): one file per agent, and what the session's transcript says of each (`Fate`). Also which tell, if any, is the prompt of the turn that just ended (#2160). |
| `src/typed.rs` | What a person typed in an agent's pane (#2509), read from the transcript at the turn's end, and the note of what a host typed itself. |
| `src/quota.rs` | The files a program's usage quota is read from, claude's accounts, and `hook statusline`. |
| `src/platform.rs` | What the fleet asks the operating system: the process table, a process's start, argv, folder, environment and program, what is in front of its terminal, the service manager's units, memory, mounts, the data folder, and what is so on the platform (`FACTS`). One file per platform in `src/platform/`, one of them compiled in, all with the same functions; `other.rs` is the one to copy. `platform/procfs.rs` and `platform/tools.rs` read what `/proc` and the BSD tools say, tested everywhere. |
| `src/provider.rs` | The model providers whose keys the fleet can ask about: `PROVIDERS`, which one a profile is pointed at, one read of a key's balance. `src/provider/<name>.rs`: one provider each. |
| `src/leftovers.rs` | Worktrees nobody owns (#1830): the host asks the likely maker, then their lead, and keeps one card a host for the rest. |
| `src/ownerless.rs` | The record of what was asked about those worktrees, and which of them a person keeps (#3301); below the host, which reads it before it removes one. |
| `src/leftovers/card.rs` | #2797: a person's yes on a card to one scratch folder of a gone agent, checked and carried out by the host. |
| `src/connected_since.rs` | Since when each project is connected (#2968): the file `repos-since.json`, its states and table, and what of a project is older. `connected::noted` writes it for a host. |
| `src/old_trees.rs` | The card about the worktrees from before the fleet, and the one of each project connected later (#2968): its file, states and table, and what counts as the person's Delete. `src/leftovers/old.rs`: the host's pass that raises it, removes on the yes and says in `doctor` what stayed. |
| `src/priority.rs` | The one order of what waits (#2823): the rank, pure, and the last known ranks on disk for the heavy queue. `src/cli/priority.rs`: `agent-fleet priority`. |
| `src/per_pr.rs` | `stats --per-pr`: tells and tokens per merged PR, per UTC day; pure. |
| `src/queued.rs` | Spawns refused for host load or disk: the host's retries of `spawn.queued`. |
| `src/handoff.rs` | An agent incarnation's replacement as one explicit state: `Handoff`, its transition table `next`, pure. |
| `src/handoff/request.rs` | A handoff's request and tree: what the replacement takes over, the `spawn.requested` the CLI or a host writes for it, and which worktree it may take. |
| `src/fleet_config.rs` | `fleet.toml`: its shape (`FleetConfig`, `Profile`, `Rule`), its validation, and which file a CLI or a host reads (`load_in`, `find_for`). A section's type lives here, not in the module that reads it. |
| `src/fleet_config/layers.rs` | `fleet.toml` per key (#2823): which place a value comes from, what of the machine's file is not taken as it would loosen a protection, and how one key's two readings differ. |
| `src/hub/goals/rules.rs`, `src/hub/goals/rules/save.rs` | The board's Rules screen of one repository (#2823): what it reads, the answer to a looser mode, and Save, which opens a pull request that changes `[merge] mode` of the repository's fleet.toml. |
| `src/merge/rules.rs` | What one repository reads differently per key: what `repo rules` prints and `doctor` names. |
| `src/fleet_config/machine.rs` | What only the machine's own `fleet.toml` sets: its sections (`[sweep]`, `[coordinator]`, `[doctor]`, `[repos]`, `mux`, …) and a reader for each. |
| `src/fleet_config/roles.rs` | `[classes]` and `[roles]` (#2823): a model by role. The roles, their classes, what a repository's file may not say, and whether a fallback keeps the class. |
| `src/fleet_config/project.rs` | What a project's `fleet.toml` sets for the work in it: `[slow]` and `[chores]`. |
| `src/brief.rs` | What a brief is made of: its template filled in, the issue it is about (`gh_issue`), and which task a spawn works on, by id and title. |
| `src/spawn.rs` | The host's spawn executor (`serve`, one pass over the requests). |
| `src/spawn/pane.rs` | Driving a spawn's pane: the readiness probe, the confirmed setup lines (identity, env export), the agent start, the brief's send (`Brief`) or the wait for the turn of a first message that names it. |
| `src/first_turn.rs` | Whether a session file holds the first message that named an agent's brief (#3290): where each program writes it is `Start::session_file`. |
| `src/pane_shell.rs` | What is typed into a pane's shell and how it is known to have arrived: a line, ctrl-c and the proof after it, whether a started program is there and whether the shell is bare before a key, the screen's last lines without a brief's. |
| `src/pane_setup.rs` | The pane's shell set up before a program starts, at a spawn and a recovery: the readiness probe, confirmed lines, variables and key files, the link that makes a word start one checked file, the out-of-memory order. |
| `src/rejects.rs` | The failed spawn answers a host process still owes: one state per request and its table of moves. |
| `src/spawn/programs.rs` | Two steps of a spawn that a program may ask for in `src/program/<kind>.rs`: the wait for its input box, and a log file of its own. |
| `src/lean.rs` | The lean start: the settings, hooks, MCP servers and flags an agent program starts with in place of the operator's own, and which folders claude trusts. |
| `src/lean/reminder.rs` | The `SessionStart` hook that names the brief's file again after a compaction: its line and its words. |
| `src/lean/guard.rs` | The `hook bash` entry of a claude the fleet starts: its line, the path in it, and whether the guard can be found, for a start, the host and `doctor`. |
| `src/spawn/routing.rs` | Which profile and host a spawn takes: `decide`, the rule match, the host's load, disk, memory and quota limits, the target and name checks. |
| `src/setup.rs` | `init` and `repo add`, `ls`, `rm`: the machine's `fleet.toml`, brief, coordinator and connected repos; `coordinator` prints the layered coordinator prompt, or with a program (`claude`) starts it with the prompt loaded. |
| `agents/coordinator.md` | The generic coordinator agent `init` installs. Public: no project, host or person names. |
| `src/dev.rs` | `agent-fleet dev`: per-worktree slots and services from `.agent-fleet/dev.toml`. |
| `src/kill.rs` | `agent-fleet kill`: the process table and the kill policy. `src/kill/hidden.rs`: a scratch host that hides its environment, proven by the database it holds open. |
| `src/kill/hook.rs` | `hook bash`: reading a shell line, and the refusals of raw kills, agents started outside herdr, herdr writes into another agent's pane and HEAD moves in a repository's own checkout. |
| `src/kill/wide.rs` | `hook bash`: what a claude the fleet widened to no questions is refused besides, where it cannot read included (#2894). |
| `src/kill/mux_stop.rs` | `hook bash`: the refusal of a command that ends a whole multiplexer server (tmux, herdr, the unit that holds the server) and every agent on it. |
| `src/kill/queue.rs` | `hook bash`: the refusal of a heavy command outside the machine's queue (`run --heavy`): the built-in list and the pattern syntax of the machine's and a repository's `[heavy] commands`. |
| `src/kill/limited.rs` | `limited` — the process-group-timeout runner every timed hook and command goes through. |
| `src/idle_state.rs` | One up agent's idle episode: the ring (quiet / idle / held n), asked-once, unmanaged; its transition table and old wire shape |
| `src/retire.rs` | `agent-fleet retire`: the guarded retire of a worktree (uncommitted changes shown and decided, its two locks, the repo's `retire` hook), as a closed pane and a failed spawn take it too. |
| `src/retire/mux_left.rs` | #2567: the tmux server a retired agent left in its scratch, with what its panes run: ended only when every part is proved, else named. |
| `src/retire/bare.rs` | The bare panes a retire closes: each listed with its proof, which is asked again right before its close (#2864). |
| `src/retire/kept.rs` | What only a tree's reflog holds, written to a bundle before the retire takes the tree (#1891), and what a noted bundle still holds. |
| `src/retire/open_pr.rs` | #3185: the host's half of `src/release_wait.rs`: the worktree, and GitHub's word on the open pull request. |
| `src/retire/reviewed.rs` | #2882: whether the repository of a reviewed pull request holds a tree's commit, asked of its remote at that moment: one proof for retire, sweep, give-up and their questions. |
| `src/retire/containers.rs` | #2882: the containers of a tree whose clone's retire hook does not run: a running one with a folder of it mounted keeps the tree, any other is named; none is touched. One limit for a pass (`Looks`). |
| `src/retire/serve.rs` | The host's side: each `retire.requested` run and answered once, with its durable journal, and `trees.requested` asked of and answered by the other hosts. |
| `src/retire_state.rs` | One `retire.requested` and its one outcome: the states, the two moves (an answer; `began`, a newer life), which outcomes mean retired. |
| `src/room.rs` | `room`: how many more agents each host has room for, a pure judgement over the folded state and the agents' recorded memory (section 1 of the room design). |
| `src/review.rs` | A profile's `review`: the reviewer the host spawns at a worker's `READY`. |
| `src/review/release.rs` | `[review] release = "ready"`: which implementers the host releases (pane closed, tree kept) and the live clean/pushed check. |
| `src/context_snapshot.rs` | The context size of a claude session as its status line last said it: one file per agent, for the host and the hooks. |
| `src/roles.rs` | The text a role starts with (#2823): `agents/<role>.md`, the machine's `rules.md`, the repository's `.agent-fleet/rules.md` of its default branch. |
| `src/rotate.rs` | `coordinator rotate`: the handover check and the detached swap to a fresh session in the same pane. |
| `src/rotate/vacancy.rs` | What is kept while no coordinator runs after a rotation (`Vacant`, #3163), and how it stands in the rotation file for an older program. |
| `src/run_mode.rs` | The host's run mode (serving, draining for a replaced binary, exiting): the states, the one transition table, who goes first between a due update and a new merge (and the lock that says so), and the work-in-flight list behind the same lock. |
| `src/tick.rs` | `coordinator tick`: the scheduler-run host/quota snapshot, probes, PR collection and change-only coordinator wake, and the time of the last completed tick; the host's ten-minute watch for PRs merged or closed outside the queue. |
| `src/tick/scheduled.rs` | The host's own `coordinator tick` (#2233): which machine runs it, when, and what a second machine's tick leaves unsaid. |
| `src/tick/handed.rs` | How a sealed host's tick hands its events to the host, which posts them (#3239): the socket pair, what the host takes, its limits. |
| `src/merge.rs` | `agent-fleet merge`: the approved-sha merge, its gate or required checks, `wait_result` (the CLI waiting for its host's `merge.result`) and `checkout` (the gate's checkout of the repo). |
| `src/job.rs` | A merge gate run as a process of its own (`agent-fleet job-run`): its directory, start, adoption by a restarted host and result. |
| `src/limits.rs` | The limits on agents' memory and tasks (#2216), switched off by default: the `[limits]` settings, the line that moves each command into a scope of its own, the slices' limits and the merge gate's. |
| `src/limits/outside.rs` | A hub, host or multiplexer server started by a limited agent's command leaves that command's scope (#2216). |
| `src/merge/labels.rs` | `[merge] label_checks` (#1563): the check runs a PR's labels ask for at the head that merges, read at admission and again before the merge. |
| `src/merge/line.rs` | The line of the merges that wait for a repository's gate lock, in the order they were asked for (#2979). |
| `src/merge/rebuild.rs` | The merge's own rebuild of committed built files that conflict (#1459), and the tree a merge of the base must have for an approval to carry over it. `.agent-fleet/rebuild.sh` says what is built here. |
| `src/merge/serve.rs` | The host's side of `merge.requested`: each run once and answered, and the watch of a queued merge until its PR is terminal. |
| `src/merge/stack.rs` | `merge --batch` (#2006): which PRs go in, their stack, the gate on it, each PR landed only as covered, and the host ending a batch whose runner died. |
| `src/doctor.rs` | Findings read off the state. |
| `src/repo_scripts.rs` | The scripts a repository hands the fleet by their place (#1902): `repo check`'s states, the word in `repo ls`, the samples in `src/samples/` and the brief for an agent that fills them in. Runs none of them. |
| `src/recommend.rs` | RETIRE/KEEP per agent with reasons, and the profile seat an idle agent holds while a spawn queues behind its cap; `doctor`'s `stale` finding shows it. Pure; it only recommends. |
| `src/lead_advice.rs` | `leads` (#2009): each lead's load and status by the `[lead_limits]`, which lead new work goes to, which is not needed, and the advice on one over its limits. Pure; it starts nobody. |
| `src/lead_advice/offers.rs` | #2576: which task nobody holds each lead that was free for 30 min could be given, and why; how many are too old to offer. Pure. |
| `src/lead_watch.rs` | The host's pass that tells the coordinator and an overloaded lead each new advice on it, once until it has been inside its limits for 6 h, from the root coordinator's host; `lead_advice.json` in the data dir says what was said. |
| `src/goal_stands.rs` | Where a goal stands (`goal_stands`): the first that fits of what waits for the operator, who works, what it waits for outside, why its agents rest, what is blocked and what nobody does. Pure. |
| `src/idle_work.rs` | #2576: why an agent at rest rests (`rest`), which work has no agent (`Work`), and which rings to a lead and the coordinator are due (`due`). Pure; it starts nobody. |
| `src/idle_work/let_go.rs` | #3185: the line to a lead about an agent that has rested for 12 hours beside its open pull request: it may go, or what is missing (`let_go`). Pure. |
| `src/work_path.rs` | #3172: work that did not reach its end: a task that ended while its issue is open, and a READY of 12 hours nobody merged. Its stage is worked out at each look (`Facts::stage`), who is told is `due`. Pure. |
| `src/idle_work/page.rs` | What the Agents page is told of it on `/board` (`rest`): why each agent at rest rests, how many are in each case, what has nobody. |
| `src/idle_watch.rs` | The host's pass over it once a minute, beside the loop of the other passes: reads the issues, asks the rule, reads again and tells; `idle_work.json` in the data dir says what was said. It asks `src/work_path.rs` too (`work_path.json`). |
| `src/issue_list.rs` | The open issues and pull requests of the repositories a lead works in, as the forge last said them (`issues.json`), and what could not be read. |
| `src/quota_pace.rs` | How long an account's quota lasts at the pace of the last day, and how many more agents at work it carries. |
| `src/asking.rs` | The rule for an agent that keeps asking for permissions (#2894): which prompts count, and when they are too many; and whether a question form is one its agent declared it waits at (#3035). |
| `src/battery.rs` | The host's watch of its battery (#2472): the root coordinator is told once at 20%, once at 10%, and once when AC is back. |
| `src/load_watch.rs` | The host's pass for the HIGH LOAD warning (#2367): while a heavy job runs, a minute of high load with memory short (or of very high load) is told to the job's owner, once per job, with its processes. |
| `src/machine_watch.rs`, `machine_watch/` | The host's watch of its own machine (#3161): memory with swap, disk and load, all the time. The file is the judge, pure: one episode for each, with its table of states. `ring.rs` has the message and the biggest programs, `serve.rs` the loop, the limit on a reading that hangs, and the notes. |
| `src/worktree.rs` | `dev ls` and `dev clean`: every connected repo's worktrees and finished branches. Also `idle_tree`, the one rule for removing a linked tree nobody owns (#1229), which the host's disk sweep shares. |
| `src/prs.rs` | `dev agents` and `dev prs`: open PRs, their health, and the agents on them. |
| `src/orphanpr.rs` | Open PRs no live agent owns, read off `gh`. |
| `src/update.rs` | `self-update`: the host pulls its clone, rebuilds and restarts. |
| `src/update/hold.rs` | What holds back the update a host on `main` would ask itself for (#3019): the time after the last one, merges, tells, and where that time is kept. |
| `src/release.rs` | What the next release is: its commit, number and notes (`release --plan`). |
| `src/version.rs` | The version a binary carries and how versions compare; `build.rs` compiles it too. |
| `src/ui.rs` | Text views. |
| `web/`, `src/board-next.html`, `src/board-app/`, `src/board-font-*.woff2`, `src/hub/app.rs` | The browser board (#1253), served at `/`: React and Astryx sources, and the files built from them (`src/tabs/Stats.tsx` holds the field of what the fleet did, `FieldCard.tsx`): the page and its modules, which `src/hub/app.rs` serves under the build's hash (#2090): what the first drawing needs, the other tabs and what only an act shows, the Cmd+K menu and a picture's viewer (`src/late.ts` names them, with what Astryx loads when first needed in the same file, `src/loadLate.ts` gets them once the board is drawn, `src/Late.tsx` is what stands where one is not there yet), the terminal code (xterm, `src/term.ts`, got by `src/loadTerm.ts`, #1767), and the fonts, which `src/hub/fonts.rs` serves to be kept by the browser (#2293). `src/address.ts` reads the page's address, `src/taskView.ts` the Tasks tab's filters and order in it, `src/useGrowing.ts` draws a long list a screen at a time, `src/newVersion.tsx` the line that says a new version of the page is ready (#1963), `src/older.tsx` the finished tasks older than a day, asked for when something that shows them is opened (#2405), `src/useBoard.ts` asks the hub for the board, waiting for news where the hub keeps a request (its first request is sent by `index.html` before the script loads), `src/Frame.tsx` is the shell with the tabs, `src/Phone.tsx` what only a phone's shell has (the bar at the bottom, More), `src/PhoneInbox.tsx` the phone's Inbox (the list, a question's screen; `src/AnswerCard.tsx` its buttons and field, `src/StateMark.tsx` an agent's state mark, `src/OpenPane.tsx` the way from a card to its agent's pane), `src/CommandBlock.tsx` a command the operator is to run and its Copy button (#1641), `src/ConnectPhone.tsx` "Connect a phone" in the side menu, the code that pairs one, its states in `src/connect.ts` (#3175), `src/seen.ts` the part of the page a phone's keyboard leaves seen (#1659), `src/tabs/` one file per tab with its pure logic beside it in `src/`, `src/keys.ts` the one table of keys (`src/BoardKeys.tsx` handles them, `src/CommandMenu.tsx` with `src/commands.ts` is Cmd/Ctrl+K, `src/KeyList.tsx` the `?` list, `src/mark.ts` the mark J and K move), `src/tabs/WaitingList.tsx` the PRs behind each of Flow's two numbers (#2126), `src/tabs/FieldCard.tsx` the Stats tab's squares and tiles (#2573), its sums and words in `src/field.ts`, what `GET /disk` answers in `src/freed.ts`, the box of details a mark shows in `src/tabs/chart.tsx`, `src/tabs/Kept.tsx` the Worktrees tab's list of what the disk sweeps kept (#1716), its rules in `src/kept.ts`, `src/across.ts` and `src/tabs/Across.tsx` the Doorbells tab's messages to and from another fleet (#2570), `src/atRest.ts` and `src/WhatIsNext.tsx` the Agents tab's words on agents at rest and what is next (#2576), `src/tabs/Goals.tsx` the goals and one goal (#2166), the presses and their windows in `src/tabs/GoalActs.tsx` over `src/goalsPress.ts`, "Not a goal" and its Undo in `src/goalNo.ts` and `src/tabs/NotAGoal.tsx`, what the pages draw alike in `src/tabs/goalParts.tsx`, what the hub sends for them and takes back in `src/goals.ts`, the tab's address and times in `src/goalsView.ts`, `src/findings.ts` the findings in plain words and the bars above the tabs, `src/theme/` the theme. The Inbox: `src/GiveTask.tsx` the prompt for a new task and the tasks sent (#1496), `src/TaskRow.tsx` one row of that list, from the board or a chat, `src/ReportEnd.tsx` the card and the reply under a report, `src/SayTo.tsx` the field that writes about a task, a report or to a goal's lead, its rules in `src/say.ts` (#3251), `src/tabs/GoalTalk.tsx` the talk on a goal's page (#2918), `src/tabs/TaskPage.tsx` one task's page, `src/FromChats.tsx` the questions a chat answered (#2192), `src/StartNew.tsx` the button on every tab's title line and the window it opens (#1535), `src/inbox.ts` its pure logic, `src/started.ts` the agents under a sent task, `src/answers.ts` a press and its Undo as one state machine, `src/inboxStore.ts` what it keeps over a reload. Files in a field (#1713): `src/attach.ts` each file's states and the references a send puts after the text, `src/upload.ts` its way to the hub, `src/Attach.tsx` the composer every field is, its tiles and the drop on the page, `src/opener.ts` who opens Start new. The Kanban: `src/kanban.ts` which column each card goes in. Panes: `src/team.ts` a lead's team summed up, and whom a card or row names, on the tabs that fold teams (#1718), `src/talk.ts` its agents' order, unread and chords, `src/splits.ts` which panes are split, `src/panes.ts` its pure logic, `src/PaneTerm.tsx` one xterm.js terminal over its socket, `src/PaneField.tsx` the field an Android touch screen types through (#1853), `src/PaneComposer.tsx` the composer beside it (its keys in `src/composing.ts`) and `src/ReadBack.tsx` its recent output (#1465), `src/paneSocket.ts` that socket's life: retries, the probe of a silent network and the input not confirmed (#1855), `src/paneMemory.ts` what a page keeps of its typing until the pane's machine has said its end (#2879), `src/termColors.ts` the light theme's colours, `src/fonts.ts` the code font's names for the theme and the terminal, `src/termFont.ts` the terminal measured again when its font comes (#2311). |
| `src/tui.rs`, `src/tui/` | The operator's screen: `tui.rs` has the loop, the keys and the tabs of the machines; `inbox.rs` the questions as they are read, `question.rs` one question and the steps of its answer, `goals.rs` the goals and what they ask, `going.rs` the keys that go to what belongs to a row and back, `rows.rs` agents and tasks, `rules.rs` who decides what in each project, `top.rs` the lines above and below, `command.rs` the `:` line, `help.rs`, `text.rs` the styles and line breaks. |
| `src/assess.rs` | How long a task may take (#2198): the finished tasks as the log has them, the usual time of a repository and of the tasks alike a title (`assess_rules.toml`), and how good those guesses were. A pure read of the log; `assess` and `GET /assess`. |
| `src/asklog.rs` | `ask log` (#1741): every question in the log with what became of it, and sums per rule and asker. |
| `src/stats.rs`, `src/bench.rs` | Metrics read off the log (`stats --log`), and the hub load test. |
| `src/board-csp.txt` | The board page's content security policy, one line with no newline: the hub sends it, the web tests' fake hubs read it |
| `src/cleanup_watch.rs` | The daily look at a repository's own cleanup (#1891): the verdicts, the offer's state table and the card; pure. The host runs the scripts (`src/host/disk.rs`). |
| `src/freed.rs` | `stats --disk` and `GET /disk`: the space retires and sweeps freed, read off the text they logged; pure, a tally that only grows. |
| `src/cleared.rs` | What one cleanup removed, by repository and kind, as measured where it was removed: the `disk.freed` records. |
| `src/files.rs` | The files the operator attaches (#1713): the kinds taken, the `[file "name" af:<ulid>.<ext>]` reference a text carries and its swap for a local path, a copy's bring, and the 7-day cleanup. Hub side `src/hub/files.rs`, host side `src/host/files.rs`. |
| `src/tokens.rs`, `src/tokens/report.rs` | the tokens each task costs (#1721): a host counts them from the Claude transcripts into `tokens.used`; `report.rs` is `stats --tokens` |
| `src/did.rs` | `stats --did` and `GET /did` (#2008): PRs merged and sent back, READY to merged, the questions to leads and to the operator; pure, a tally that only grows. `src/did/waiting.rs`: the time lost waiting, and for whom. `src/did/kinds.rs`: what the fleet did for the person, by kind; `src/did/names.rs`: the same by name, whose words are read from the log when asked for. `src/did/field.rs`: the rows `GET /did/field` gives the Stats page (#2573), with titles and question texts. |
| `src/flow.rs` | `stats --flow`, the board's and tui's Flow panel: READY→merged lead time, PRs waiting for review and for merge, idle seat-hours per project; pure over the log and the PR lifecycles. |
| `src/scorecard.rs` | `stats`: the per-profile scorecard (speed, quality, predictability), pure over the event log. |
| `build.rs` | Embeds the commit the binary is built from. |
| `scripts/merge-gate.sh` | The merge-result gate for a machine's `[merge] gate` (#1051): builds and tests the merge of the PR head into the base tip, made locally (#1084), or a batch's stack on it (#2006), with `cargo fmt --check`, Clippy and the tests of what changed plus the guards it lists (#2696; a changed script runs the tests that name it; the whole suite where a change maps to no test or is one of the gate's own scripts, or with `AGENT_FLEET_GATE_FULL=1`; nothing is built where GitHub's required checks passed the very tree and the PR leaves CI, scripts and build files alone), so the tests of unchanged modules are not run before a merge: main's run on GitHub runs them; a change of `src/board-next.html` or `web/` also runs `webkit-gate.sh`, the WebKit tests in Playwright's container (once, five times when `web/package.json`, `web/bun.lock` or anything under `web/src/theme/` changed; no Bun, docker or image on the host refuses, #2113); without tmux it says that the live tmux tests are skipped; `merge-gate.known-failures` lists the #740 tests it skips. With `AGENT_FLEET_REPLAY_DB` set on the merging host, a PR touching the reducer or event types also gets `agent-fleet api replay` of that log against the base tip's build (#1052); a changed fold refuses unless the PR body names every path that differs, in lines of the form `replay: expected /lead_load /hosts/*/session` (bare paths, space-separated; a path covers what is below it, `*` is the replay's mask and no pattern; a line with no path covers nothing; in a stack the lines of the PRs that touch the reducer count together). WebKit runs beside the cargo steps, and the replay's fold beside the compile of the tests and the tests (with under 30 GB of memory available, `AGENT_FLEET_GATE_FOLD_MIN_MB`, it starts after the compile); each `merge gate:` line has its UTC clock time; the first red one refuses and the others are stopped (#2696), and a WebKit red beside the others is run once more by itself. A failed cargo step prints `gate-report.sh`'s short account of it and keeps its whole output in `merge-gate.logs/<pr>.log` beside the checkout (#1760). Up to 3 failed tests get a second run by themselves, listed in #2536 (#2224). |
| `tests/` | Tests that run the built binary, the README diagram check, the check that no new pair of modules uses each other (`module_pairs.rs`), the check that no module names an agent program more often (`program_names.rs`), the check that no product code runs `git worktree prune` (`worktree_prune.rs`), and the [state machine example](docs/STATE-MACHINES.md). |
| `assets/icon/` | The fleet's icon: `ship.svg` is the master (Lucide's `Ship`, its licence in `LICENSE.lucide`), and `node assets/icon/render.mjs` makes `desktop/icons/`, `mobile/app/icons/icon.png`, the favicon in `web/index.html` and the previews beside it (wants `web/`'s packages and Playwright's Chromium; build `web/` after it). Never change those by hand. |
| `docs/images/` | Screenshots, and the animated diagrams of the README and the guide: `diagrams.html` is their source, `uv run docs/images/render-diagrams.py` re-renders the GIFs. `old-worktrees-card.png` is the board's card about worktrees from before the fleet, with invented paths. `stats.png` is the board's Stats tab with the invented data of `web/test/fieldFixture.ts`: `npm run picture:stats` in `web/` takes it again (after `npm ci`; wants ffmpeg and `npx playwright install chromium`). `demo.gif` is a recording of a throwaway fleet, taken by hand (#1836): no script here renders it again, so take it anew when the board it shows has changed much. |

## Conventions

- **To add something of a known kind**, a program or a host pass, say, follow its recipe in
  [docs/EXTENDING.md](docs/EXTENDING.md).
- **A new event type** is a variant in `src/event.rs` (`Known`, `type_name`, `writers`), a case
  in `State::apply` (`src/state.rs`), a row in `docs/PROTOCOL.md`, and a regenerated schema:
  `cargo run -q -- api schema > schema/agent-fleet.schema.json`. The schema test fails until the
  last step is done.
  An event only one context reads gets its case in that context's `fold_<context>`
  (`src/state/<context>.rs`), and its variant joins the dispatch arm in `fold_one` that calls
  that method. `every_variant_fold_one_dispatches_has_an_arm_in_its_fold` fails while the two
  lists differ: a variant only in the dispatch arm would fold to nothing. A context with no
  `fold_<context>` yet gets one, and its file goes in that test's `files` list; the test also
  fails while that list and the methods `fold_one` calls differ in number.
- **The reducer is pure**: no I/O, no clock. Test it by folding events. Its code (`src/state.rs`
  and `src/state/`) calls none of the modules built on it: review, doctor, stuck, chores,
  broadcast and idle. What the reducer needs of theirs lives in a state child, and they re-export
  it. Its tests may read a folded state through those modules (doctor's findings, say).
- **Tests live next to the code** they cover, in a `#[cfg(test)]` module. Tests that need the
  built binary, and standalone examples, go in `tests/`. Use temp directories, never a real data or config directory.
- **Docs change in the same commit as the code.** `docs/PROTOCOL.md` describes what the code
  does; a behaviour change without its PROTOCOL.md change is not done. If a command's `--help`
  changes, update the command table in
  [docs/GUIDE.md](docs/GUIDE.md#commands) from `agent-fleet --help`.
- **The board in `web/` is built and committed.** `cargo build` embeds `src/board-next.html` and
  `src/board-app/` and needs no Bun or Node. `bun run build` also copies the page to the ignored
  `web/.page/`, which `cargo build` embeds instead while no web source is newer than it (#2006); the
  jobs that hand out a program build it (`scripts/build-page.sh`), set `AGENT_FLEET_PAGE=built`, under
  which the copy in git is an error, and ask the built program (`scripts/check-page.sh`). After a change in `web/`, run `bun install && bun run build && bun run test`
  there (Bun, the version `web/package.json` names, runs the tests too, and `ON_NODE` in `web/test/shards.ts` takes them back to Node; the browser tests want
  `bun run --bun playwright install chromium` once) and commit the built files with it.
  Never merge those by hand: on a conflict take either side and build again (`agent-fleet
  merge` does this itself for an approved PR whose only conflicts are the files
  `.agent-fleet/rebuild.sh --list` names; a machine that merges needs that Bun). `bun run dev`
  serves the page against the hub in `AGENT_FLEET_HUB` (the first URL of a list). Use Astryx
  components and theme tokens, no CSS of our own; `bun run --bun astryx component <Name>` prints a
    component's props. `web/test/look.test.ts` counts the raw controls, colours and corners that
  stand outside them and refuses more.
- **WebKit on a Linux machine without its libraries** runs in Playwright's own image, whose tag is
  the `playwright` version of `web/package.json`. After `bun install` in `web/`, from the checkout:
  `docker run --rm --init --ipc=host --network none -u $(id -u):$(id -g) -e HOME=/tmp -e AGENT_FLEET_REQUIRE_WEBKIT=1 -v "$PWD":/work -w /work/web mcr.microsoft.com/playwright:v1.64.1-noble node test/shards.ts webkit`.
  Without `AGENT_FLEET_REQUIRE_WEBKIT` a WebKit that cannot start is skipped, which looks green.
- **This repo is public.** No hostnames, user names, home paths, tokens, or private project names
  in code, docs, tests, commit messages or PR text. Use `owner/repo`, `/path/to/checkout`,
  `laptop`, `/Users/you`.

## Pull requests

Branch from `main` and open the PR against `main`. Keep it to one change. To catch up with
`main`, merge it into your branch. The PR body states:

- **What changed and why**, and the issue it closes.
- **Checks run**, with their results (`cargo fmt --check`, the tests you ran by name, clippy and
  `cargo test` on GitHub at the head, any manual run).
- **What you did not verify**, for example macOS when you tested on Linux, or a multi-machine
  setup.
- **What the change owes** (#2836): one line `<name>: <answer>` for each that
  `scripts/merge-gate.sh --owes` prints; `none` needs a reason. The merge gate refuses a body
  without them. The table is `owes_table` in that script.

## Releases

A release is one press: the workflow `Release` (`.github/workflows/release.yml`), started by hand
on `main`. Its number is in its tag, `0.1.2` with no `v`: major and minor from `Cargo.toml` (raise
them in a PR), the patch one above the last release. Nothing pushes a tag by hand: a pushed tag
releases nothing.

### Before each press: read what is half on the wire

`main` may hold a reader whose writer is not merged yet (`AGENTS.md`, the wire rule). Read the list
of them before every press, so that a release does not carry half of one unnoticed. A machine on
releases needs the release with the reader installed before the release with the writer: never both
halves in one.

1. Start from the last list on [#2003](https://github.com/kirmalyshev/agent-fleet/issues/2003).
2. Add what is new on the wire since the last release, field by field:

   ```sh
   fields() { git cat-file -p "${1}:schema/agent-fleet.schema.json" |
     jq -r 'paths | select(.[-2]? == "properties") | "\(.[-3]).\(.[-1])"' | sort -u; }
   diff <(fields <last release>) <(fields origin/main) | grep '^>' | grep -v '^> [0-9]'
   git grep -n -i -E 'no (writer|host|command)[^.]* yet|writes it yet|readers first' -- src docs
   ```

   A file a machine or a repository writes (`fleet.toml`) is not in the schema: read the PRs.
3. For each entry, look in the code for what writes it (`git grep 'Known::<Event>'`, or the field
   set to more than `None`). The words "no writer" alone mislead: such comments stay after the
   writer is in. The search does not cover a new value of an old string field, or what the board
   and the hub say to each other over HTTP.
4. Post the new list on #2003. A writer on `main` whose reader is not in the last release holds the
   press. A PR's `By hand:` lines head the notes.

### The press

1. `pick` takes the newest commit of `main` after the last release whose Linux jobs all passed, of
   which no Mac job failed, and whose workflow files equal `main`'s. A Mac job that was thrown out,
   waits or runs says nothing, so merges need not pause for a press. `agent-fleet release --plan`
   in a whole clone shows the same.
   With nothing binary-affecting since the last release, the run ends green and says so.
   To release a commit that was checked, while merges go on, give it as the run's input `commit`
   (`--commit`, 40 hex): it must be on `main` after the last release, with every Linux job and
   `build-macos` passed and `main`'s workflow files, else the run ends red and says what is
   missing. A merge that changes `.github/workflows` still has to wait.
2. `start` makes the branch `release-candidate/<version>` at that commit and starts
   `release-build.yml` on it, so that the attestation names the commit. That run deletes the branch.
3. `Release build` builds both programs and starts each (the Mac one on Apple Silicon; with no
   runner, nothing is released and pressing again is safe). Where `build-macos` of the commit did
   not pass on `main`, it runs those tests itself (`mac-test.yml`): a press may then end red on a
   Mac test, with nothing released. Then it publishes `SHA256SUMS`, the
   programs and their attestation, which creates the tag. A failure before that leaves no tag. It
   makes the commit's `build-<commit>` mark too where `main` made none: a Mac takes no release
   without it.
4. It starts `homebrew.yml` and `desktop.yml` on the tag. `homebrew` fills the formula from the
   sums, pushes it to the tap (`kirmalyshev/homebrew-tap`, as `Formula/agent-fleet.rb`) and
   installs it on Linux and Apple Silicon. It needs a deploy key with write access to the tap, the
   secret `HOMEBREW_TAP_DEPLOY_KEY` of the environment `homebrew-tap`, which must admit the tag
   pattern `[0-9]*.[0-9]*.[0-9]*`.
5. After it is out, check from outside that a Mac finds it: `git ls-remote --tags origin
   'refs/tags/build-<commit>'` of the release's commit answers, as `update.rs` asks.
6. The desktop app's installers are signed and added to that release on a Mac:
   [scripts/sign/README.md](scripts/sign/README.md).

**A release did not come:** look at the run of `Release` first (nothing to release, a build already
under way, or the build was not started; its summary says which), then at the run of `Release
build` on `release-candidate/<version>`, which builds and publishes. Once the release is out,
`Homebrew` and `Desktop app` are runs of their own on the tag, and each can fail by itself. A
mended proof is tried before the next release with `gh workflow run homebrew.yml --ref <branch> -f
version=<version>`: the proof alone, with that branch's script, for the release the tap holds; the
tap is not touched.

A job that failed for no fault of the commit (a flaky test, a runner) is run again with
`gh run rerun <run> --failed`, or the button is pressed again while nothing is published. Without
the tap's key, or when the `homebrew` job cannot do it, do its work by hand from a checkout of the
tag, then push:

```sh
gh release download <version> -p SHA256SUMS
git clone https://github.com/kirmalyshev/homebrew-tap ../homebrew-tap
scripts/homebrew-tap-update.sh <version> SHA256SUMS ../homebrew-tap
git -C ../homebrew-tap push
```

To try the formula before a release, give the script a `file://` folder that holds the two
programs and their sums as a third argument, and install the result from a local tap
(`brew tap-new`).

## CI

`.github/workflows/rust.yml` runs on every push to `main` and every PR against it. On Linux it
checks formatting and runs clippy with warnings as errors in one job (`clippy`) and tests in another
(`test`), both required of a PR; on macOS it runs
the tests on the Intel macOS runner image, without debug info, in two jobs that each build only
what they run: `mac-unit` the program's unit tests, `mac-rest` every test of `tests/`, the install
check and the Homebrew formula. `build-macos` is their sum, the one name to ask for. Every step
has its own timeout; a cache step that hits its timeout leaves a cold build, not a failed job. The
macOS jobs have no separate build step because `cargo test` already compiles what it runs;
`mac-rest` alone saves their cache. On Linux `scripts/ci-test.sh` builds every test binary once and runs those of `tests/`
beside the crate's own; the few it names run in `setup-e2e` instead (`ci-test.sh elsewhere`). Both
runs get an empty `TMPDIR` that must be empty afterwards: a test takes away what
it makes, also when it fails. Only a push to `main` saves the Rust cache (`.github/actions/rust-cache`,
which also downloads the pinned toolchain meanwhile); a pull request restores it. `main` restores
only a cache of the same `Cargo.toml` and `Cargo.lock`, so that it saves no old results beside new
ones; a `target/` restored over its limit (unpacked bytes) is named in a warning, and `main` then
builds clean. The `test` job alone optimises the dependencies (`.github/cargo-test.toml`, part of its
cache key). After each push `prune-caches` leaves the newest 2 Rust caches of each job.

**No PR waits for a Mac before its merge** (#1563). `main` is checked on a Mac after each merge or
lot of merges: a push to `main` always runs the Mac jobs, a macOS host takes only a commit that it
passed on, and a release needs it green on its very commit. The label `mac` is a tool, not a gate:
an author sets it to see a Mac run before the merge, for code no Mac has run (code only macOS
compiles, or a change to how processes are found, stopped or files deleted there). Nobody waits
for them: `build-macos` is not a required check, and this repository sets no `[merge] label_checks`.

The phone app's `ios` job (`.github/workflows/mobile.yml`) follows the same rule: on a PR only with
the label `mac`; on each push to `main` that can change the app, one running and one waiting, a
newer push replacing the waiting one; by night and by hand. For `ios` on a PR, set the label before
the push, or start the Phone app workflow by hand on the branch. So a commit of `main` may have no `ios`
run of its own. Nothing releases the phone app today. Whatever does one day needs `ios` green on the
very commit it releases: it starts a run there and waits for it, never taking a neighbour's.

On a pull request the `test` job, and `setup-e2e` for the tests it runs, also fail when a test prints that it has been running for over 60 seconds.
The live `tmux` tests run on a Mac apart from these, in `.github/workflows/tmux-mac.yml`: daily,
by hand and at each release, on Apple Silicon. A failure there opens or updates one issue; a day
with no runner is only said. A job no machine took is tried once on the other Mac (`macos-15`,
`macos-26`), here and in the Homebrew proof; a failed test is not tried again.
The `clippy` job holds every check that only reads the code: `cargo fmt --check`, clippy, clippy for
the Mac target on Linux (`scripts/clippy-mac.sh`: it finds what a Mac would not compile or lint,
not what it would do differently) and, on a PR, `scripts/lint-agents.sh`.
While `main` is red, in a repository with a `[merge] gate` whose branch requires a status check, the leads and the coordinator are told, and `agent-fleet merge` takes (beside a PR that no red workflow's `paths` can reach) only a PR
whose body names the failed commit on a line `Fixes-main: <sha>`. A newer run for the same PR cancels the superseded one so stale runs do not compete for
macOS runners. Each push to `main` runs its Linux jobs at once; each Mac job there runs two at a
time (a push takes the second slot when its run's number is odd), a running one is not cancelled,
and GitHub replaces a waiting one of the same slot with a newer push's. `build-macos` is then
skipped, unless a part failed. The web tests
run on three machines (`web-shard`, the files of each in `web/test/shards.ts`: a new file goes to
the first), the one that needs the built hub runs in `host-install`, and `web` passes only when all
did, and `setup-e2e`, which runs `agent-fleet setup` on a clean machine beside them. One of the three builds the page from `web/` and fails if the committed file differs.
On a PR whose changed files the web tests are known not to read (`scripts/web-shard-skip.sh`), the
three shards skip their steps and say so; any other file, or a list that cannot be read, runs them,
and `main` always runs them. Their checkout is sparse: a test that starts to read a new file outside
`web/` adds it there and in the script.
A PR that changes `setup`, its scripts or the Homebrew formula also runs `setup-clean.yml`:
`scripts/setup-brew.sh` in Homebrew's Linux container. Its Apple Silicon job runs only when the
workflow is started by hand (`gh workflow run setup-clean.yml`). No publish waits for either.
`gh workflow run setup-clean.yml -f program='the released program'` sets up on a Mac what
`brew install` gives instead (`-f mac=macos-26` for the other runner), with
`scripts/setup-e2e.sh` of that release's tag, and ends with the times and `setup --check`.
`-f mux=tmux` sets up a tmux fleet instead, with `scripts/setup-released-tmux.sh` of the branch.
A PR that changes `docs/START.md`, and each release, run `start-commands.yml`: every `agent-fleet`
command of that page must be one the program in the Homebrew formula knows
(`scripts/start-commands.py`, which also says the mark for a command only a newer release has).
The test browser is cached by the Playwright version, and `scripts/playwright-install.sh` gives its
download two tries of 90 s each. A second try waits until what the first started has ended.
On a push to `main` only: `web-webkit` runs Start new on an iPhone in WebKit (installed by the same
script, which gives the system packages two tries of 150 s, the second from
another mirror, and the download two more; not cached; without WebKit those tests are skipped) and, a second time,
the files `WEBKIT_TOO` in `web/test/shards.ts` names; and `test` runs
`tests/two_hosts.rs`.
CI must be green before a PR merges.

On a push to `main` the release binary is built as `cargo install` does on a host, for Linux x86_64
by the `binary` job; the macOS arm64 one is built nightly (`mac-binary.yml`) and by each release.
Once every other job is green, `publish` attests the file and publishes it as the prerelease `build-<commit>`; the newest 20 are kept, and that of every
released commit.
A commit whose run was dropped or not green has no build, nor has one GitHub refuses the job's token
because its workflow files differ from `main`'s; a later one holds its changes.

`linux-program` publishes the Linux x86_64 program as `linux-<commit>` once every Linux check is
green, without waiting for the Mac, attested by the run of its commit; the newest 20 are kept. It
is what a Linux host of `main` downloads instead of building, and the mark it goes by
([Self-update](docs/PROTOCOL.md#self-update)). A 5xx answer or a lost connection while publishing
is tried again for about 5 minutes. With no mark published the job ends red, which holds merges:
run it again (`gh run rerun <run> --failed`; the built program is kept one day).
