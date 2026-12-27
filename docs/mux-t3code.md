# T3 Code as a mux backend: research note (#1169, step 1)

Docs only. No code, and T3 Code was never installed or run: every claim below is from reading
the upstream source at `pingdotgg/t3code` commit `fa5043560b5a495202d6eaf12278a1be327801ec`
(MIT; its trademark policy needs any fork or product to say it is unofficial, `TRADEMARK.md`).
Paths are relative to that repo. "Not confirmed" marks what only a running server can settle.
The port side is `src/mux.rs`, `src/mux/orca.rs` (the method list in `Orca::call`),
`src/mux/tmux.rs`; the backend shape is #777.

## Verdict

A T3 Code backend is feasible for the **reader** (list threads, their state, their transcript)
and for **send, interrupt and archive**. It is not a pane backend: T3 Code owns the agent
process and the agent has no terminal, so four things the host takes for granted have no
mapping: the agent's pid, the screen, key presses, and the fleet's own command line and
environment for the agent. The operator has decided on those; see "Decisions".

## 1. The server API

T3 Code is a Node server (`t3 serve` headless, or the desktop app embedding it) that wraps the
provider CLIs and serves web, desktop and mobile clients (`AGENTS.md`, top; `docs/user/cli.md`,
"Running and connecting"). Three surfaces exist.

- **MCP over HTTP at `<origin>/mcp`.** The documented one for outside programs
  (`docs/user/outside-agents.md`). It is what `t3 thread` itself uses: the CLI mints an MCP
  client session and calls tools through `session.call(tool, args)`
  (`apps/server/src/cli/thread.ts:226-262`, `:273-311`). Results carry `structuredContent`
  that decodes against the schemas in `packages/contracts/src/orchestratorMcp.ts`; a missing tool
  is JSON-RPC error `-32602 "Tool '<name>' not found"` (`thread.ts:241-250`). The transport
  keys on an `mcp-method` request header and has an `events/stream` method
  (`apps/server/src/mcp/McpHttpServer.ts:219-221`, `:354-363`). One `reqwest` call per tool
  fits the existing dependency (`Cargo.toml`: `reqwest` with `json`, `stream`), so no new crate.
- **The WebSocket RPC** the web, desktop and mobile clients use (`apps/server/src/ws.ts`,
  `packages/contracts`). Typed per method with per-RPC scopes (`docs/internals/04_environment-auth.md`,
  "WebSocket tickets and per-RPC authorization"). Not read in
  depth; it is a client wire, not a published API, and I recommend against it.
- **The `t3 thread` CLI** (`start`, `send`, `show`, `configure`, `list`; `--json`, `--wait`;
  `docs/user/outside-agents.md`, "Host scripts"). It runs on the server machine as the same OS
  user, reads the server's runtime state file for its origin, and issues its own session
  against the server's database (`thread.ts:281-311`), so it only works on that machine.
  It has no stop. A backend would need MCP anyway.

**Auth.** `/mcp` accepts only a bearer session whose subject is `mcp-client`
(`apps/server/src/auth/EnvironmentAuth.ts:89`, `:1738-1743`). Such a session carries an access
level, `read-only` or a runtime-mode ceiling up to `full-access`, and lives 30 days
(`EnvironmentAuth.ts:90`, `:1780-1789`; `outside-agents.md`, "Approve access"). Ways to get
one: OAuth PKCE with a person approving (`apps/server/src/auth/McpOAuth.ts`;
`claude mcp login t3 --no-browser` on a headless host), or `t3 auth session issue`
(`apps/server/src/cli/auth.ts:293-318`, flags `--scopes --ttl --label --subject`). **Not
confirmed:** that `t3 auth session issue --subject mcp-client` yields a token `/mcp` accepts
with the right scopes; that is the cheap path for a headless host and the first thing to try
once the operator allows a server.

**Stability.** The tool surface is a product API for agents, not a versioned one. The CLI
itself tells a user to "update the t3 CLI to match the server" when a result does not decode
(`thread.ts:226-232`). The reader needs recorded answers in tests (step 2) and must treat a
missing tool or an undecodable result as "backend unavailable", not as an empty list.

## 2. A session and its state

**Vocabulary** (`docs/internals/00_glossary.md`): a *thread* is the durable conversation, a *run*
(turn) one user-to-agent cycle, a *session* the provider runtime attached to a thread, which
"can be stopped and resumed without deleting the thread". A *project* is a directory on the
server. This is the mapping unit: **one fleet pane = one T3 thread**, the pane id its
`threadId`.

**Start.** `t3_thread_launch` (`apps/server/src/mcp/toolkits/project/tools.ts:163-237`): needs
`projectId` (or `scratch`), `title`, optional `message` (first prompt; omit it for an idle
thread), `modelSelection`, `runtimeMode` (`approval-required`, `auto-accept-edits`, `auto`,
`full-access`; `packages/contracts/src/providerPolicy.ts:25`), `interactionMode`,
`workspaceStrategy` (`root`, `worktree` from a base ref, or `existing_worktree` with a
`worktreePath`), and `clientRequestId`. It returns `threadId`, `runId`, `status`. The mode
"cannot exceed" the caller's session ceiling. A project must exist first (`t3_project_create`,
`t3 project add`; `project/tools.ts:86`).

`clientRequestId` makes the launch idempotent: the thread id is derived from the caller's
request namespace and that id, and `t3_thread_list` with the same `clientRequestId` finds it
(`apps/server/src/mcp/OrchestratorMcpService.ts:4027-4034`; `outside-agents.md`: a missing
thread "can mean the launch is still in flight"). For an outside client the namespace is
per-session; for a thread it is the provider session id
(`apps/server/src/mcp/McpSessionRegistry.ts:136`). **Not confirmed:** the namespace of an
outside bearer client across restarts of the host. The host must not rely on it to recover
a launch; it records the `threadId` the launch returned.

**State.** `t3_thread_list` and `t3_thread_read` return `status`: `idle`, or a run status of
`preparing | queued | starting | running | waiting | completed | interrupted | failed |
cancelled | rolled_back` (`orchestratorMcp.ts:377`, `orchestrationV2.ts:835-846`), plus
`waitingForInput` (a question or approval waits; `orchestratorMcp.ts:486`),
`pendingRequestCount`, `pendingQuestionRequestIds`, `archived` (`:556-559`), `latestRunId`,
`activeRunId`, `providerInstanceId`, `model`, `worktreePath`, `branch`, `updatedAt`. The CLI
itself prints `needs input` for `waitingForInput` (`outside-agents.md`, last bullets).

Proposed map to herdr's agent status (the poller's `Pane::status` words):

| T3 Code | herdr word |
| --- | --- |
| `waitingForInput` true, or run `waiting` with `pendingRequestCount > 0` | `blocked` |
| `preparing`, `queued`, `starting`, `running` | `working` |
| `idle`, `completed`, `interrupted`, `failed`, `cancelled`, `rolled_back` | `idle` |
| thread `archived`, or unreadable | not listed / `unknown` |

A failed run and a finished one are both `idle` to herdr, as a crashed agent at a prompt is on
the other backends; the failure is in the transcript. **Not confirmed:** whether `waiting`
without a pending request exists (the run status is declared; its producer was not traced).

**Transcript, not screen.** `t3_thread_read` (`orchestrator/tools.ts:259`) returns
`items[]` with `type`, `text`, `commandOutput`, `status`, `createdBy`, `position`; paged by
`afterPosition`/`beforePosition`, `limit` max 100, `maxCharsPerItem` max 20 000
(`orchestratorMcp.ts:617`, item shape just above it). There is no terminal screen. A
`pane.read` can be rendered as the last N items as plain text, in order; it is a transcript,
and a fleet probe that scrapes a screen (`screen_status` on tmux) must not run on it.

**Waiting.** `t3_thread_wait` blocks on a run, `timeoutMs` default 30 000, max 45 000, returns
`timedOut`, `status`, `pendingQuestionRequestIds` (`orchestratorMcp.ts:664-697`). T3's own CLI
slices waits at 15 s so a run that asks a question is noticed (`thread.ts:55-60`). The backend
should use the same poll for `agent.wait`, not one long wait.

## 3. Input and stop

- **Send.** `t3_thread_send` with `mode`: `auto` (start an idle thread, steer a running turn,
  or queue), `queue`, `steer`, `restart` (`orchestrator/tools.ts:291`, `orchestratorMcp.ts:630`).
  Returns `delivery` of `started | queued | steered | restarted`. Text only. A pending
  question is answered with `t3_pending_request` (`thread/tools.ts:151`), not by sending text.
- **Interrupt.** `t3_thread_interrupt` (`orchestrator/tools.ts:318`); with `stop: true` it does
  what the Stop button does: interrupts the running turn, holds queued messages, ends PR
  watches, stops delegated tasks (`orchestratorMcp.ts:700-720`).
- **Force stop.** `t3_thread_force_stop` "can kill the thread's agent process", is marked
  "only when the user asks", and is hidden from agents running inside a thread
  (`orchestrator/tools.ts:330-341`). The fleet must never call it on its own.
- **Close.** No delete tool was found among the MCP tools. A thread is durable by design
  (glossary); `t3_thread_organize` can `archive` it (`thread/tools.ts:37-72`). A `thread.delete`
  command exists in the contracts (`packages/contracts/src/orchestrationV2.ts:3635`) but no
  MCP tool for it was found. So "close" = interrupt with `stop`, then archive. The thread and
  its history stay in the person's T3 Code; say so in the GUIDE.

## 4. Mapping, method by method

The method list is `Orca::call` (`src/mux/orca.rs`, 349-576); tmux answers the same ones.

| Port method | T3 Code | Notes |
| --- | --- | --- |
| `ping` | `tools/list`, or `t3_environment_read` (`environment/tools.ts:68`) | ready = answers with a valid session |
| `agent.list`, `agent.get` | `t3_thread_list` (`projectId`, cursor, limit 100) + the ledger | see section 5; page until `nextCursor` is null |
| `agent.rename` | `t3_thread_update` `action:'rename'` (`orchestrator/tools.ts:274`) | the title carries the fleet name |
| `workspace.create` | `t3_thread_launch` with no `message` (idle thread) | root pane = the thread |
| `worktree.create` / `.remove` | fleet makes the tree with plain `git`, as tmux does (`Tmux::worktree_create_in`), then `existing_worktree` | do not let T3 own the tree: retire's proof (#902) stays the fleet's |
| `agent.start` | `t3_thread_launch` / first `t3_thread_send` with the brief, `modelSelection` from `kind` | **`args` and `env` have no mapping**, see section 6 |
| `agent.prompt`, `pane.send_input` | `t3_thread_send` | `enter` is implied |
| `agent.wait` | `t3_thread_wait` sliced at 15 s, or poll `t3_thread_list` | |
| `pane.read`, `agent.read` | `t3_thread_read` rendered as text | transcript, not a screen |
| `pane.wait_for_output` | poll `t3_thread_read` for the marker | |
| `pane.close` | `t3_thread_interrupt{stop:true}` then `t3_thread_organize archive`, **only for a proved fleet thread** | |
| `workspace.close` | no-op, as on Orca | a workspace is its thread |
| `events.subscribe` | `mux::feed` poller over `t3_thread_list` | see below |
| `pane.send_keys`, `agent.send_keys` | **no mapping** except one: Ctrl-C / Escape = `t3_thread_interrupt` | any other key: `unknown_method` |
| `pane.process_info` | **no mapping**: no shell pid | `unknown_method`; callers must cope (Orca fails it for a terminal made before the host started, `orca.rs`) |

**Events.** T3 has a push stream, MCP `events/stream` and webhook leases (up to 1 h, the latest
1 000 milestones in memory, for turns, approvals, guests, PR watch, workflows;
`outside-agents.md`, "Available tools and limits"; `McpHttpServer.ts:354-363`). It is
milestones, not a pane list, and a lease expires. Per #1148's shape, take the snapshot from
`t3_thread_list` on the shared `mux::feed` poller and diff it: `Pane { name, cwd:
worktreePath, kind: provider driver, status, server: 0 }`. A server restart is a changed
`server` only if T3 exposes a boot id; **not confirmed**, so a thread id (stable across
restarts, since a thread is durable) is the key and `server` stays 0.

## 5. Fleet thread or a person's

T3 Code stores no free-form label on a thread. What I found is `createdBy` (`user | agent |
system`) and `creationSource` (`web | mobile | mcp | provider | server`)
(`orchestrationV2.ts:104-114`), which the fleet's own launches and any other MCP client (the
person's `t3 thread start`, a Claude Code with the T3 MCP) share, so they do not tell them
apart. The session's `label` (`EnvironmentAuth.ts:1789`) is on the session, and no thread
field records it; **not confirmed** by a running server.

The fields the fleet can set are the title, and a `group` `{id, name}` (`t3_thread_group`,
`thread/tools.ts:83-96`; shown by `t3_thread_list`, `orchestratorMcp.ts:482`). The group tool
exists only with Settings > Labs > Thread groups on (`McpInvocationContext.hiddenWhileThreadGroupsOff`).
Both can be changed by the person, so neither is proof alone.

Rule for the backend (#902: act only on positive proof):

1. **The ledger is the proof.** The host records, on disk, every `threadId` its own launch
   returned, under its instance (a new file with `#[serde(default)]` fields, written before
   the first send). A thread is the fleet's only if its id is in this ledger.
2. The title prefix `fleet:<name>` (no thread groups, by decision) is for the person's
   eyes and for `agent.list`'s name; the list shows an unledgered thread with that title as
   **not ours** and never acts on it.
3. `interrupt`, `archive` and `send` refuse any thread not in the ledger, as `Tmux`
   refuses an unmarked window (`@fleet`, `tmux.rs`).
4. The session is the fleet's own: a dedicated `mcp-client` session with a label naming the
   instance, so the person can revoke it in Settings > Sharing & access.

A person's threads are listable by that session (an MCP client sees `allProjects`), so the
backend never reads their transcripts: `agent.list` returns ledgered threads only.

## 6. What does not map

- **The agent process.** T3's provider adapters start and own it (`docs/internals/03_providers.md`,
  "Process, setup, and security boundaries"). The host cannot give it a pty, a command line
  or per-launch environment variables: those live in the T3 provider instance's settings
  (environment variables and launch arguments, `docs/user/providers-claude.md`). So
  `fleet.toml`'s `args`, `env`, `unset` (`src/fleet_config.rs`, 269-277) do not apply per launch;
  the operator configures a T3 provider instance. **Not confirmed:** whether the agent can be
  handed `AGENT_FLEET_*` per thread (identity: `Mux::told_instance`); without it, `agent-fleet`
  inside the agent finds no hub, as a herdr pane's CLI finds it from `HERDR_*`. A per-provider-
  instance env would give one identity to all threads, which the host cannot use.
- **Pids.** `Mux::holds(procs, pid)` and the pid-based proofs (stuck, kill, unmanaged-agent
  scan) cannot count a T3-run agent: no pid is listed. T3's own `AGENTS.md` ("The three ways
  to hurt yourself") bars killing by pattern, which is the same rule as #902. Consequence: the
  fleet's `agent-fleet kill` has no process to prove for a T3 thread; its stop is the
  thread-level `interrupt`.
- **Keys and screen** (above). Hooks that read a terminal do not run.
- **`reads_herdr_ground()`** is `false`, as for Orca: T3's worktrees (if it makes any) are not
  herdr's, and the fleet makes its own.
- **Runtime-mode ceiling.** The fleet's session level caps every thread. A fleet agent that must
  run without asking needs `full-access` on the session (`thread.ts:289-296` does the same
  for its CLI) and `runtimeMode` on launch; otherwise it blocks on approvals. Settings default
  new threads to Full access (`docs/user/permission-modes.md:5`); an administrator's managed
  policy can cap it (`docs/user/managed-policy.md`).

## 7. Headless

Yes. `t3 serve` starts the server without a browser (`--lan --tailscale-serve --host --port
--base-dir`; `docs/user/cli.md`), and `t3 service install` runs it as a systemd user unit with
lingering on Linux (`docs/user/background-service.md`). It binds localhost by default and
`t3 up --lan` opens the LAN, gated by pairing. `t3 mcp url` prints the MCP endpoint
(`outside-agents.md`). Providers must be installed and signed in on that host
(`README.md`, "Sign in to an agent"). The desktop app is not needed. **Not confirmed:**
the memory and CPU cost with several fleet threads, and whether `t3 serve` needs a display for
the preview browser (docs say `t3 browser setup` is only for the headless preview browser,
`cli.md`).

Config proposal for step 3: `fleet.toml` `mux = "t3code"` plus `[t3code] url = "http://127.0.0.1:<port>"`
and `token_file` (a path, never the token inline), `project` (the id the fleet's threads live
in).

## Spike results (a throwaway server, run once)

One `t3 serve` v0.1.17 (npm, temp `--base-dir`, temp `HOME`, `127.0.0.1` only, no provider signed in,
so no agent ran and nothing was spent). The source read above is a later commit than 0.1.17;
what follows is observed on 0.1.17.

- **Headless token: works.** `t3 auth session issue --subject mcp-client --token-only
  --base-dir <dir>` (run as the server's OS user) prints a bearer token that `/mcp` accepts:
  `initialize` returned 200 with `mcp-session-id` and `serverInfo` "T3 Code 0.1.17", then
  `tools/list` (67 tools; `t3_thread_group` is absent, as the Labs flag is off) and
  `tools/call`. Plain JSON in, JSON out; no SSE needed for these calls.
- **But its access is `approval-required`, not full.** The CLI issues a session with no runtime-mode
  ceiling, so `t3_project_create` fails `capability_denied` ("needs a ... full-access client").
  Fix: add the project once with `t3 project add <dir> --base-dir <dir>` (works), then
  `t3_thread_launch` with the default `approval-required` mode succeeds. A fleet agent that
  must not stop on approvals needs a `full-access` session, which only OAuth approval or
  the T3 CLI's own internal path gives; **open** for the writer's first run.
- **`t3_thread_launch` with no message makes an idle thread** (needs `modelSelection`
  `{instanceId, model}`; `orchestrator_capabilities` lists them). The thread id was
  `mcp:launch:<sha256>`, the same from a second MCP session with the same `clientRequestId`
  (`t3_thread_list ... clientRequestId` found it). So the id is derived from the key, not the
  session: the host can re-derive and find a launch after a restart. `createdBy` is `agent`,
  `creationSource` `mcp` for it.
- **Stop and close.** `t3_thread_interrupt {stop:true}` on an idle thread: `no_active_run`.
  `t3_thread_organize archive`: `{sequence}`. After it `t3_thread_read` shows
  `archived: true` and the thread **disappears from `t3_thread_list`** (even with
  `allProjects`). The ledger, not the list, must say a closed thread is closed.
- **Identity reach.** Per-thread environment: **none found**. The only environment a provider
  process gets from T3 is the provider instance's `environment` list in server settings
  (`packages/contracts/src/providerInstance.ts:83`), static per instance; no MCP tool edits it
  (`t3_environment_preferences_update` lists only five unrelated fields,
  `apps/server/src/mcp/toolkits/environment/tools.ts:85-96`). So `AGENT_FLEET_INSTANCE` and
  the hub URL and token path can reach every thread through one provider instance set up by
  the operator; an agent's own id cannot. Not run with a real agent (none signed in on the
  spike): **unconfirmed** that the variable reaches the agent's shell. The first version
  passes the agent id in the prompt.
- **A side effect to expect.** T3 probes the installed provider CLIs at startup and starts
  them as children of the server (a `codex` showed up in the tree). Fleet tools that scan
  for agent processes will see them; they are T3's, not the fleet's.

## Decisions (operator, 2026-12-20)

1. **Per-launch args and env: not mapped.** The operator configures a T3 provider instance; the
   fleet gives its identity to the agent in the brief (agent id), and the instance carries the
   instance-level environment.
2. **Token and spike:** the spike above was allowed; the headless token works as shown.
3. **Close = interrupt with `stop`, then archive.** The GUIDE says the thread's history stays in
   T3 Code.
4. **Mark = title prefix `fleet:<name>` only.** No thread groups.
5. **Identity in the brief, through `--as`.** A T3 thread has no shell and no per-thread
   environment, so the brief names `AGENT_FLEET_AGENT`, `AGENT_FLEET_INSTANCE` and the repo's
   `AGENT_FLEET_PROJECT` for the agent to put in front of each fleet command.
6. **Full access by OAuth.** The writer's session runs `full-access` once the operator has
   approved it by OAuth, one time. The headless token stays `approval-required`; a fleet agent
   on it asks before it acts. The first version runs on the token and does not need the OAuth
   session to work.

## As built (first version)

- **Status map.** `idle` is `idle`; `preparing`, `queued`, `starting`, `running` are `working`;
  `waiting`, `waitingForInput` true or a pending request are `blocked`; a finished run
  (`completed`, `interrupted`, `cancelled`, `rolled_back`) is `done`; a `failed` one is `idle`
  (#2157).
- **A failed run** (observed on 0.1.17 with Claude signed out). The send is accepted as `starting`
  and the run is `failed` about a second later, after an assistant message `Not logged in · Please
  run /login`. The reason is an item of `type: "error"` with the run's `runId`, listed only by
  `t3_thread_read` with `view: "activity"`; `t3 thread show` prints it as `error`.
- **Reader.** `t3_thread_list` is asked for the fleet's project only (`projectId`), so the
  operator's other threads are not read every two seconds. An answer with no `threads` array or
  a cursor that is not a number is an error, never a shorter list. A ledger thread the list
  does not hold is read with `t3_thread_read`; it is gone only when the read says
  `archived: true` or `thread_not_found`. Any other failure fails the poll and keeps the pane.
- **Close.** Interrupt with `stop`, then archive. `no_active_run` on the interrupt (an idle or
  finished thread, the normal case) is not a failure; the archive still goes out.
- **A lost launch.** The launch arguments are stored in the ledger before the call. T3 answers a
  repeated launch of one `clientRequestId` with the same thread (observed on 0.1.17), so closing
  a `reserved` entry sends them once more and archives the thread it gets back.

## A T3 Code started from a terminal pane (0.1.17, tried)

T3 Code hands the environment it was started with to its chats. With its desktop app started
from a tmux pane, a chat's shell had `TMUX` and `TMUX_PANE` beside its own `T3CODE_THREAD_ID`;
from a herdr pane, `HERDR_ENV`, `HERDR_SOCKET_PATH`, `HERDR_PANE_ID` and the rest, so
`agent-fleet` there would read and write as that pane's agent. With the `t3` command line server
in a tmux pane, its `claude` had the same marks. A shell whose thread id one of the fleet's two
files of chats names and that has a pane's mark is therefore nobody (`mux/taken.rs`), and such a
chat is not taken in. A chat the fleet has in neither file still acts as that pane's agent.

## Still open

Full-access session for the writer; whether a provider-instance variable reaches the agent; the
WebSocket RPC (skimmed only); `events/stream` payloads.

## What I could not confirm

The spike settled token minting; what is left: the exact
`events/stream` payloads, `waiting` semantics, boot id, outside-client request namespace
across restarts, whether `existing_worktree` accepts a path outside the project's repo, and
per-thread environment. Also the WebSocket RPC was only skimmed, and the 40 000-file
repository was read by search, not end to end.
