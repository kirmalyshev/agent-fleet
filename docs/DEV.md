# `agent-fleet dev`: per-worktree dev environments

Every git worktree of a repository gets a **slot**: its own ports and its own values (a database
name, a cache index). Services run per worktree; shared infrastructure (containers) runs once.
`dev up` in one worktree never touches another worktree's processes or ports. The repository
describes itself in `.agent-fleet/dev.toml`; a repository's `./dev` can be
`exec agent-fleet dev "$@"`.

## Commands

Run them anywhere inside the worktree.

| Command | What |
|---|---|
| `dev up [--<service>…] [--all]` | Start the infra, then the named services (`api` works as well as `--api`). Bare `up` starts the infra only. Refuses a port that something else listens on. Waits for each service's health; on failure prints the last 20 log lines, stops the service and exits non-zero. Prints the URLs. |
| `dev down [--release]` | Stop this worktree's services: TERM to the process group, KILL after 10 s. A group counts as the service's only while its leader runs with the recorded start time, or, the leader gone, every member started after it; a reused group id is never signalled. Never stops the infra. `--release` also frees the slot and deletes the worktree's state and logs. |
| `dev restart [--<service>…]` | Bare: stop and start the recorded set, every service `up` started in this worktree (it survives a crash and `down`). With names: only those. |
| `dev status` | Each service: `starting`, `running`, `failed: <why>` or `stopped`; `healthy`/`unhealthy` while a group is up, and `env changed since start` when its rendered env differs from the one it started with. |
| `dev logs [service]` | `tail -F` one service's log, or all of them. |
| `dev env` | The rendered `[env]`, one `KEY=value` per line. |
| `dev url` | Each service's URL. |
| `dev info` | JSON: slot, id, root, main, ports, env, services (running, pid, phase, url, log), the recorded set. |
| `dev prune` | Run anywhere. Frees the claim, state and logs of each worktree in your `slots.json` that is gone from disk and runs no service any more — a database-only claim of a deleted checkout is dropped too. A deleted worktree whose services still run, or whose processes cannot be inspected, keeps its slot, and the line names them. |
| `dev ls`, `dev clean` | Across every connected repository: each worktree's branch, PR, slot, ports and running services, and which finished worktrees and branches `clean` retires. Before it retires a worktree, `clean` runs its `dev down --release`. See [Clean up worktrees](GUIDE.md#clean-up-worktrees) in the guide. |
| `dev db setup\|reset\|drop` | Run the `[db]` command with the `[env]`, in the root. `reset` and `drop` refuse when another of your worktrees that still exists, or another user, uses the same database name (see [Slots](#slots)). After `drop` succeeds it stops the services and frees the slot, as `down --release`. |
| `dev test <name> [args…]` | Run `[test.<name>]` with the `[env]` and the test's own `env`; the args go after its `run`, and its exit code is `dev test`'s. |
| `dev agents` | The fleet's agents in the repository you are in, on this machine: state, slot, branch, the branch's open PR and its health, worktree. |
| `dev prs` | Your open PRs in every connected repository, with their health and the agents on each: those in a worktree of that branch on this machine, and the owners of open tasks whose url is the PR. |

A PR's health, coloured on a terminal: `conflict` (red), else `failing` when a check failed (red),
else `pending` while a check runs (yellow), else `unknown` until GitHub has worked out whether it
merges (yellow; it does on the first ask), else `ok` (green). `gh` (`AGENT_FLEET_GH`) reads them,
one `gh pr list` per repository.

Name services bare when they share a name with a global flag: `dev up hub`, not `dev up --hub`.

## `.agent-fleet/dev.toml`

```toml
[slots]
max = 31                     # highest slot; slot 0 is the main checkout's (default 31)
step = 10                    # port = base + step * slot (default 10)
ports = { api = 8990, web = 8991 }

[env]                        # exported to every service and printed by `dev env`
DB_NAME = "app_{id}"
CACHE_DB = "{slot}"

[infra]                      # shared by all worktrees, never stopped by `down`
up = "docker compose up -d postgres redis"
health = ["pg_isready -h 127.0.0.1 -p 5435"]

[services.api]
dir = "server"               # relative to the worktree root (default: the root)
before = "make deps && make migrate"     # run before start, in dir; must exit 0
run = "make serve PORT={port.api}"
health = "http://127.0.0.1:{port.api}/health"   # URL (2xx) or a command (exit 0)
timeout = 120                # seconds to wait for health (default 60)
url = "http://localhost:{port.api}"      # shown by `dev url` and `dev up`

[services.web]
dir = "web"
run = "npm start"
env = { PORT = "{port.web}" }            # on top of [env], for this service only

[db]                         # for `dev db`
name = "app_{id}"            # the database this worktree uses: what reset and drop check
setup = "make db-create migrate"
reset = "make db-reset"
drop = "dropdb --if-exists app_{id}"

[test.unit]                  # `dev test unit [args…]`
dir = "server"
run = "pytest"
env = { CACHE_OFFSET = "{slot}" }
```

Every value except `max`, `step` and the port bases is a template:

| Placeholder | Value |
|---|---|
| `{slot}` | The worktree's slot. |
| `{id}` | A short stable name: the worktree's directory name, lowercased, other characters `_`. |
| `{port.<name>}` | `ports.<name> + step * slot`. A name not in `ports` is an error. |
| `{root}` | The worktree's absolute path. |
| `{state}` | The worktree's state directory (see [Slots](#slots)): for data a throwaway service keeps; `down --release` deletes it. |

Any other `{…}`, such as a shell's `${HOME}`, stays as it is. Commands run with `sh -c`, in the
service's `dir`, with the process environment plus `[env]` plus the service's `env`. Unknown keys,
a misspelt port and a port past 65535 at slot `max` are errors at load, with the line or the key.

The infra's `up` runs only when one of its `health` checks fails (or it has none); then `dev up`
waits up to 120 s for every check to pass.

A port counts as taken when something accepts a connection on `127.0.0.1:<port>` or it cannot be
bound. The ports a service's own templates name are checked before it starts, except the ones a
running service of the same worktree also names.

## For agents: writing a `dev.toml`

Write the file at `.agent-fleet/dev.toml` in the repository root and commit it. Every worktree
then has it.

1. Find how the repository starts each service now: its README, `Makefile`, `package.json`,
   `docker-compose.yml`, `Procfile`, or its own `./dev`. Copy the commands as they are.
2. Give every port a service listens on a name and a base under `[slots] ports`. Use the
   port the repository uses today as the base, so the main checkout (slot 0) keeps it. Then
   replace each hard-coded port in `run`, `env`, `health` and `url` with `{port.<name>}`. A
   hard-coded port makes two worktrees collide.
3. Give every value that two worktrees must not share a template: a database name
   (`app_{id}`), a cache index (`{slot}`), a temp directory (`/tmp/app-{id}`). Put values
   every service needs in `[env]`, and values for one service in its own `env`.
4. Put containers and other things every worktree shares under `[infra]`, never in a
   service: `down` never stops infra. Give `[infra]` a `health` check, so `up` skips it when
   it already runs.
5. Give each service a `health`: a URL that answers 2xx when the service is ready, or a
   command that exits 0. Without one, `up` cannot tell a crash from a start.
6. Keep `max * step` small enough that every port stays at or below 65535, and make `step`
   larger than the number of ports, so slots do not overlap.

Minimal file:

```toml
[slots]
ports = { api = 8990 }

[services.api]
run = "make serve PORT={port.api}"
health = "http://127.0.0.1:{port.api}/health"
url = "http://localhost:{port.api}"
```

Check it in a linked worktree, never only in the main checkout:

```sh
agent-fleet dev info          # loads the file: errors name the line or the key; claims the slot
agent-fleet dev up --all      # starts everything on this worktree's ports and waits for health
agent-fleet dev status
agent-fleet dev down
```

The loader rejects:

- A key it does not know, such as a misspelt `helth`. The error names the line.
- `{port.x}` when `ports` has no `x`. The error names the key that uses it.
- A port past 65535 at slot `max`.
- A service named `all`, or a name with characters other than letters, digits, `-` and `_`.

A shell's `${VAR}` is left as is, so `run = "serve --port ${PORT}"` with
`env = { PORT = "{port.api}" }` works.

## Slots

- The main checkout is slot 0. A linked worktree claims the lowest free slot ≥ 1 on first use
  and keeps it while it exists; `dev down --release` frees it, as does `dev clean` when
  it retires the worktree, and `dev prune` once the worktree is deleted and its services stopped.
- Each user's claims are in `<data dir>/dev/slots.json` (worktree path → its slot and the
  database it uses, for every repository), changed under an exclusive `flock`. A pre-state-machine
  `dbs.json` is folded into it once, then removed.
- Users on one machine share ports, so each user also publishes the slots they hold to
  `/var/tmp/agent-fleet-dev/<uid>.json` (temp file + rename, under the directory's `.lock`). A new
  slot must be free in every user's file. Nobody writes another user's file, and a write a crash
  interrupted is repaired by the next claim or registry write: the shared files are a view of
  `slots.json`, derived again each time. The directory must be owned by root or by you, and sticky when others may
  write it; `dev` creates it `1777` when it is missing. For several users, create it once as root:
  `sudo install -d -m 1777 /var/tmp/agent-fleet-dev`. `AGENT_FLEET_DEV_SHARED` names another
  directory.
- A worktree that runs a worktree-opening `dev` command (`up`, `status`, `db`, …) in a repo with
  a `[db]` records its rendered `name` in its claim
  and publishes the names of your worktrees that still exist to `<shared dir>/<uid>.dbs.json`.
  `dev db reset|drop` refuses a name another entry holds. `down --release` and `db drop` forget
  the worktree's name, `dev prune` a deleted worktree's.
- A worktree's state is in `<data dir>/dev/<slot>-<id>/`: `state.json` (the recorded set, and
  each service's run: `starting`, `running` — the process group, its leader's start time and env —
  or `failed`, until the next attempt or `down`) and `<service>.log`. Nothing is written inside
  the worktree.

`<data dir>` is `AGENT_FLEET_HOME`, else the default instance's data directory.

**Rollback.** An older binary cannot read these files in their current shape (`slots.json` values
are claim objects, `running` in `state.json` is a phase object). Before you run an older binary
against the same data dir, run `dev down` in each worktree to stop its services, then delete
`<data dir>/dev/slots.json`, `<data dir>/dev/dbs.json`, each `<data dir>/dev/<slot>-<id>/state.json`,
and `<shared dir>/<uid>.json` and `<shared dir>/<uid>.dbs.json`. The older binary claims slots
again on first use.

## This repository's own `dev.toml`

`.agent-fleet/dev.toml` in this repository gives each worktree a throwaway fleet, so a contributor
never tests against the fleet they run:

```sh
./dev up hub                          # builds, starts a hub on 17710 + 10 * slot, data in {state}/fleet
set -a; eval "$(./dev env)"; set +a   # this shell's agent-fleet now talks to it
agent-fleet ps
./dev up host                         # optional, from a herdr pane: a host reporting to it
./dev down --release                  # stops both and deletes the hub's data
```

`./dev env` sets `AGENT_FLEET_HUB`, `AGENT_FLEET_TOKEN_FILE` and `AGENT_FLEET_INSTANCE=dev-<id>`;
the instance keeps the shell's spool and replica in `<data dir>/instances/dev-<id>`, away from
your real fleet's. `down` never leaves the hub or host running, which `agent-fleet kill` refuses
to stop.

## A scratch fleet (a hub and host to try a change on)

A **scratch host** is one whose data dir is disposable. It takes no multiplexer it was not
given and does nothing that reaches the live fleet ([PROTOCOL.md](PROTOCOL.md#scratch-hosts)).
Build first (`cargo build`), then from the repository:

```sh
(t=$(mktemp -d "${TMPDIR:-/tmp}/af.XXXXXX") &&
  printf 'mux = "tmux"\nbrief = "brief.md"\n' >"$t/fleet.toml" &&
  export HOME="$t" AGENT_FLEET_HOME="$t" AGENT_FLEET_CONFIG_DIR="$t" TMUX_TMPDIR="$t" &&
  unset HERDR_SOCKET_PATH HERDR_SESSION HERDR_PANE_ID HERDR_ENV AGENT_FLEET_HUB \
    AGENT_FLEET_AGENT AGENT_FLEET_INSTANCE AGENT_FLEET_TOKEN_FILE &&
  b="$PWD/target/debug/agent-fleet" && echo "scratch fleet in $t" &&
  { timeout 20m "$b" hub --listen 127.0.0.1:0 >"$t/hub.log" 2>&1 & } && sleep 2 &&
  timeout --foreground 20m "$b" host --session scratch)
```

Both end by themselves after 20 minutes: keep the `timeout`, since `agent-fleet kill` cannot
stop a scratch host (#1589). The data is in your own scratch folder (an agent's `TMPDIR`). The
host's first lines must say `SCRATCH host`; if they do not, your `TMPDIR` is not disposable
space, so stop it and use `TMPDIR=/tmp`. If tmux answers `File name too long`, set
`TMUX_TMPDIR=$(mktemp -d /tmp/af.XXXXXX)`. macOS has `timeout` in `coreutils`.
