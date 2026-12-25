# Adding to the fleet

One recipe for each kind of addition. The compiler or a test names the steps you forget, except
where a recipe says otherwise. What a word means and who owns a rule: [CONTEXTS.md](CONTEXTS.md).

| To add | Its own file | Beside it |
|---|---|---|
| [an agent program](#an-agent-program) | `src/program/<kind>.rs` | 2 lines in `src/program.rs`, 2 docs |
| [a provider of API keys](#a-provider-of-api-keys) | `src/provider/<name>.rs` | 2 lines in `src/provider.rs` |
| [a platform](#a-platform) | `src/platform/<name>.rs` | the `cfg` lines in `src/platform.rs` |
| [an event type](#an-event-type) | none | `src/event.rs`, the fold, `docs/PROTOCOL.md`, the schema |
| [a host pass](#a-host-pass) (an optimization, a check, a cleanup) | `src/<name>.rs` | a line each in `src/main.rs`, `src/host_loops.rs` and the code map |
| [a tracked number](#a-tracked-number) | none | the event's struct, where it is measured, `docs/PROTOCOL.md`, the schema |

## An agent program

1. Copy `src/program/template.rs` to `src/program/<kind>.rs` and delete its test. Every answer in
   it is the careful one, with a comment on what another answer changes. Change only what you saw
   the program do.
2. In `src/program.rs` add `mod <kind>;` and a line in `PROGRAMS`.
3. Give it a profile in `docs/fleet.example.toml` and a row in the table of `docs/START.md`, which
   says what was tried and what was not.
4. Set `offered` once it has run on a fleet; until then `init` does not suggest it.

The kill guard protects its process from the moment it stands in `PROGRAMS`. Do not compare a kind
with a name anywhere else: `tests/program_names.rs` refuses it. If the fleet has to know something
new about programs, add a field to `Program`; the build then asks every program, the template too.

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
