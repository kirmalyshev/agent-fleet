# Adding to the fleet

One recipe for each kind of addition. The compiler or a test names the steps you forget, except
where a recipe says otherwise. What a word means and who owns a rule: [CONTEXTS.md](CONTEXTS.md).

| To add | Its own file | Beside it |
|---|---|---|
| [an agent program](#an-agent-program) | `programs/<kind>.toml`, or `src/program/<kind>.rs` | a line in `src/program/file.rs`, or 2 in `src/program.rs`; 2 docs |
| [a provider of API keys](#a-provider-of-api-keys) | `src/provider/<name>.rs` | 2 lines in `src/provider.rs` |
| [a platform](#a-platform) | `src/platform/<name>.rs` | the `cfg` lines in `src/platform.rs` |
| [an event type](#an-event-type) | none | `src/event.rs`, the fold, `docs/PROTOCOL.md`, the schema |
| [a host pass](#a-host-pass) (an optimization, a check, a cleanup) | `src/<name>.rs` | a line each in `src/main.rs`, `src/host_loops.rs` and the code map |
| [a tracked number](#a-tracked-number) | none | the event's struct, where it is measured, `docs/PROTOCOL.md`, the schema |

## An agent program

A file, when the fleet needs to know no more of the program than a file can say; else Rust.

### As a file

The file is `<kind>.toml`. Its name is the kind. Every key is optional, and a question it does not
answer gets the careful answer, the one an unknown program gets:

| Key | Says | Left out |
|---|---|---|
| `process` | its process's name and its executable on `PATH`, at most 15 characters | the kind |
| `coordinator.args` | the arguments that start it as the coordinator, with `{prompt}` and `{opening}` in them. Each start warns that no guard reaches it | `agent-fleet coordinator` does not start it; a spawn may still make it the coordinator, with a warning |
| `levels` | the arguments of each permission level above its default, lowest first, such as `[["--auto"]]` (#2894) | a shipped program must name them: the test `each_program_reads_its_levels` fails |
| `newline` | what Shift+Enter in the board's terminal types, such as `"\n"` for Ctrl+J: its input box takes that for a new line | the terminal's Enter, which sends |
| `offered = "alone"` | `init` writes it a profile. Shipped files only | `init` does not look for it |
| `screen.state` | the phrases of its screen, in `working` and `idle` (both needed), `asking` and `limited` | the screen tells nothing, and tmux does not start it |
| `screen.blocking` | a screen that holds it before its brief: a `cause` and the `lines` that all show | no such screen is known |

`programs/opencode.toml` shows both tables; its words are read off its source, not off a pane. A phrase set
matches when one of the screen's last 15 lines holds every phrase of it, case ignored. Read the
words off real panes: a wrong one leaves an agent `unknown`, or rings it while it works.

**What a file's word proves:** nothing. On tmux it is all the fleet has of the state, so it rings
and shows the agent, and no rule retires the agent on it: not `idle.auto_retire` for a finished
task or a recorded review, and not the release of an implementer's pane. Its lead is rung and
retires it. herdr reads states itself, and there those rules act as for any program.

- **On one machine:** put it in `programs/` in that machine's agent-fleet config folder
  (`AGENT_FLEET_CONFIG_DIR`, else the platform's; the default instance's, for every instance).
  The host reads the folder when it starts. No file replaces a program the fleet already has, or
  names a shell, an interpreter or a tool of the fleet as its process. A file is taken whole or
  refused whole; `agent-fleet doctor` names the programs from the folder and why a file was
  refused. The kill guard protects no process of a refused file.
- **For every machine:** put it in `programs/`, add it to `SHIPPED` and to `build` in
  `src/program/file.rs`, then do steps 3 and 4 below.

On herdr, only a kind `herdr agent start --kind` takes can be spawned. tmux starts only a program
whose screen tells its state. A host refuses to spawn a kind it knows no program for, and
`agent-fleet doctor` lists the profiles that name one.

### In Rust

1. Copy `src/program/template.rs` to `src/program/<kind>.rs` and delete its test. Every answer in
   it is the careful one, with a comment on what another answer changes. Change only what you saw
   the program do. Say at its head why a file cannot.
   `start.guard` says where the fleet's guard reaches it. Only where it goes with the start
   (`OnStart`) does `agent-fleet coordinator` start it (`start::coordinates`), and then it needs no
   more: the general start (`Coordinator::USUAL`) has it read its prompt from a file. A spawn and
   a handoff take every program and warn where the guard does not reach (`start::unguarded`).
2. In `src/program.rs` add `mod <kind>;` and a line in `IN_CODE`.
   Its `asking.levels` names its permission levels (#2894): the test
   `each_program_reads_its_levels` fails for a program with none, so one that truly has no level
   is excepted there, with the reason.
3. Give it a profile in `docs/fleet.example.toml` and a row in the table of `docs/START.md`, which
   says what was tried and what was not.
4. Set `offered` once it has run on a fleet; until then `init` does not suggest it.

The kill guard protects its process from the moment the fleet knows it. Do not compare a kind with
a name anywhere else: `tests/program_names.rs` refuses it. If the fleet has to know something new
about programs, add a field to `Program`; the build then asks every program in code, the template
too, and the careful answer in `src/program/file.rs`. A field the reducer reads is asked of
`Program::in_code` alone, and no file sets it.

### Its limits

Plans differ, so record what the program reports before the fleet takes anything for granted
(#2876). For the program, say:

1. **Which windows** it reports, by name and length, and where they are read (`account.quota`).
2. **What a plan without one of them reports**: the window left out, a zero, a field gone. "Not
   said" is never 0 and never full.
3. **A real report as a test case** in `tests/fixtures/quota/`, with the program's version and the
   date in its `README.md`, and nothing that names a person or an account. More than one plan
   where there is one. A report put together by hand is marked as rebuilt.

"Not known" is an allowed answer: `quota: Quota::Unread`, and `agent-fleet doctor` then says of
its profiles that their limits are not known.

## A provider of API keys

1. Copy `src/provider/openrouter.rs` to `src/provider/<name>.rs`: the site its keys are for, where
   the balance is read, and how the answer is parsed.
2. In `src/provider.rs` add `mod <name>;` and a line in `PROVIDERS`.

A key goes only to the site named there. It works for each program whose `account.endpoint` is
answered.

## A platform

1. Copy `src/platform/other.rs` to `src/platform/<name>.rs` and answer what the system can tell.
   "Cannot be told" is an answer: the callers take it as unknown and never as proof.
2. In `src/platform.rs` add its `mod` and `use` lines, and its name to the two
   `not(any(target_os = …))`.
3. Parsers of a tool's output go in `src/platform/tools.rs`, so that their tests run everywhere.

Not all of it stands there yet: `tests/platform_names.txt` lists the modules that still ask for the
platform themselves, first of all `src/scan/open_files.rs`. A new platform gets their fallback, and
nothing points at them. Read that list.

## An event type

1. In `src/event.rs`: its struct with `#[serde(deny_unknown_fields)]`, a variant of `Known`, its
   name in `type_name` and who may send it in `writers`.
2. A case in the fold: in `fold_<context>` when one context reads it, else in `State::apply`. A new
   field of `State` takes `#[serde(default)]`.
3. A row in `docs/PROTOCOL.md`, then
   `agent-fleet api schema > schema/agent-fleet.schema.json`.

**No test catches this:** an older binary must be able to read the log. The reader ships first; the
writer follows in a later PR, once the reader runs on the hub and every host (the wire rule in
[AGENTS.md](../AGENTS.md)).

A message to an agent needs no event: it is a tell, `agent-fleet tell <agent> <TYPE> <ref> <text>`,
and its type is a word.

## A host pass

Something the host does again and again: an optimization, a check, a cleanup.

1. A module `src/<name>.rs` with the decision as a pure function of the state and the time, and
   `serve(host, state, …)`, which carries it out. Test the decision without a host.
2. `mod <name>;` in `src/main.rs`, a call in `requests_loop` (`src/host_loops.rs`), and a row in the
   code map of [CONTRIBUTING.md](../CONTRIBUTING.md#code-map).
3. If a person may turn it off or tune it, a section type in `src/fleet_config.rs`.

The passes run one after the other every 5 seconds, spawning among them, so a slow one holds up the
rest: keep the time of the last run, and put slow work in a task of its own, as `chores::serve`
does. A pass that deletes or stops something needs positive proof, from `src/proof.rs` for a process
and `tree::may_retire` for a worktree.

## A tracked number

1. A field in the struct that carries it: `MachineStats` for the machine, `HostStats` for the host
   process, `AgentUsage` for an agent (`src/event.rs`). Make it an `Option` with
   `#[serde(default, skip_serializing_if = "Option::is_none")]`.
2. Where it is measured: `src/stats.rs` for the first two. What the system is asked for goes through
   `src/platform.rs`.
3. Its name in the event's row of `docs/PROTOCOL.md`, and the schema, as for an event.
4. Where it is shown, if anywhere: `src/top.rs`, `src/doctor.rs`, the board in `web/`.

A new field follows the wire rule too: first the PR that reads it, then the one that sends it.

A number read from a program's own files is an answer of the program, in `account` of `Program`:
`quota` for what is left, `sessions` for the transcripts that tokens are counted from.
