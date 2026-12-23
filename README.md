# agent-fleet

agent-fleet helps you run several AI coding agents at the same time. The agents (Claude Code,
Codex, OMP, Devin CLI and others) run in [herdr](https://herdr.dev) terminal panes, on one machine or a
few. agent-fleet starts each agent on a GitHub issue in its own worktree, shows what every agent
is doing, gives each task one owner, delivers messages, and finds stuck agents, stray processes
and forgotten worktrees. One Rust binary, no runtime. Linux and macOS.

![The hub keeps the event log; a host on each machine sends events up and keeps a replica of the log, and watches the agents' herdr panes](docs/images/hub-and-hosts.gif)

## Install

You need Rust, [herdr](https://herdr.dev), git, [gh](https://cli.github.com) (signed in) and
lsof. Keep the clone on `main`: `self-update` pulls it later.

```sh
git clone https://github.com/kirmalyshev/agent-fleet
cd agent-fleet
cargo install --locked --path .        # puts agent-fleet in ~/.cargo/bin
agent-fleet init                       # this machine's fleet.toml, brief.md and coordinator.md
```

## If an agent installs this for you

For the agent: after [Install](#install), run the hub and the host from the quick start, then
bring your person to the web board. Do not open the TUI unless they ask.

- Start a coordinator, so there is someone to talk to:
  `agent-fleet coordinator claude --pane <herdr pane at a shell prompt>`.
- Give them the address `agent-fleet ui --url` prints, and the lines `agent-fleet init` ends with:
  how to sign in, what Inbox and Panes are for, how to start an agent, where the guide is.
- If the hub is on another machine than theirs, `init` also prints the two `ssh` commands they run
  themselves. Never print the token into your chat.

## Quick start

On one machine, with herdr running:

```sh
agent-fleet hub &                      # the event log; first start writes a token file
agent-fleet host &                     # in a herdr pane; elsewhere add --herdr-socket and --session
agent-fleet ui                         # the web board, in your browser
export AGENT_FLEET_AGENT=agent:laptop/main/me   # outside an agent pane: who you are
cd <checkout of owner/repo>
agent-fleet repo add owner/repo        # connect the repository
agent-fleet spawn owner/repo#123       # an agent on issue 123, in its own worktree and pane
agent-fleet ps                         # what every agent is doing
agent-fleet tui                        # the same fleet in the terminal
agent-fleet retire <agent>             # close the agent and remove its worktree
```

## How it works

Every fact is an event in one log on the hub. The state, and every view of it, is computed
from the events in order.

![Two agents claim the same task at once: the hub gives it to the first and answers the second with 409](docs/images/claim.gif)

Claiming a task is the one thing that needs the hub's answer. If someone already holds the task,
the hub answers 409, so two agents never do the same work.

![An issue goes through the rules in fleet.toml, first match wins: label:agy to Gemini on linux-box, label:review to Opus, the default rule last to Devin; a profile at its cap hands the spawn to its fallback](docs/images/routing.gif)

`spawn` picks the agent and the machine from the rules in `fleet.toml`, by the issue's labels and
title; the first match wins. A
profile at its cap or out of quota hands the work to its fallback.

![The six steps of a task: issue, spawn, work, PR with verdict, gate and merge, retire; a red gate sends the agent back to work](docs/images/task-life.gif)

One issue, one branch, one pull request. `merge` needs a READY verdict on the hub
(`agent-fleet verdict <owner/repo>#<pr> READY <full head sha>`, from the reviewer or a lead —
never the implementer) and a green gate; `retire` then closes the pane and removes the worktree.

![A tell as a doorbell: msg.sent reaches the hub, the recipient's host types it into the pane, sees the agent start working and writes msg.delivered; the agent marks it read](docs/images/doorbell.gif)

`agent-fleet tell` is a doorbell. The host types the message into the agent's prompt and records
`msg.delivered` when the agent starts working; a message without it is visibly lost and retried.
`agent-fleet rename <agent> <new-name>` renames a live agent in the hub and in herdr; its task,
roles and queued tells move with it, and its old name still reaches it. `agent-fleet task rename`
changes a task's slug or title.

![Agent states: working, idle or blocked, agent.stuck with its cause, back to working when the lead answers; done once the PR is merged, then retired](docs/images/agent-states.gif)

When an agent stops, the host reads the cause from the screen and tells the agent's lead. A
process that is alive but not progressing is `HUNG`; one whose agent is gone is `ORPHAN`.

![What piles up (worktrees, dev slots, simulators, orphan processes, merged branches) and who cleans it: retire removes an agent's worktree, the host's watch stops orphans and reports simulators, dev clean retires finished worktrees with their dev slots and branches; below the disk floor a host takes no spawns](docs/images/cleanup.gif)

Three cleaners keep the disk free: `retire`, the host's watch and `agent-fleet dev clean`. Below
the disk floor a host takes no new agents.

## More

- [docs/GUIDE.md](docs/GUIDE.md): the whole manual. Setup and services, wiring the agents, the
  TUI, configuration, routing, roles, the glossary, security and
  [every command](docs/GUIDE.md#commands).
- [docs/PROTOCOL.md](docs/PROTOCOL.md): the spec. Events, the rules the hub enforces, the HTTP
  API, doorbells, presence, spawning, self-update, killing processes.
- [docs/](docs/README.md): the other documents.
- [docs/README.blatnoy.ru.md](docs/README.blatnoy.ru.md): the fleet again, in Russian camp slang.
- [CONTRIBUTING.md](CONTRIBUTING.md): build, test, the code map and the conventions.
- [SECURITY.md](SECURITY.md): the trust model and how to report a vulnerability.

MIT licensed. See [LICENSE](LICENSE).

If agent-fleet is useful to you, [sponsor its development](https://github.com/sponsors/kirmalyshev).
