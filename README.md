# agent-fleet

Run a team of AI coding agents on your GitHub repositories, and answer only the questions that
need you.

## The problem

Agents are fast. You are not the fast part any more: you are the one they wait for. With 3 agents
you keep up. With 10, or 35, every question, every "is this right?" and every stuck terminal
lands on one head: yours.

agent-fleet is there so that you decide less, switch context less and do less routine work.

<img width="500" alt="Without a fleet, six agents each put a question to you. With agent-fleet, agents report to leads, leads to a coordinator, and only your decisions reach you." src="docs/images/bottleneck.png">

## The idea: a team, not a crowd

Tasks go down. Reports and questions come up.

| Who | Does |
|---|---|
| **You** | Give the goal. Say "this is good, that is not". |
| **Coordinator** | One agent that words each task, hands it out and watches the whole fleet. |
| **Lead** | An agent that owns one track: its pull requests, its quality, its merges. |
| **Agents** | Each does one task and reports. |

A track can have a finish ("ship the app") or none ("watch the error reports"). A track without
one gets a [standing lead](docs/GUIDE.md#standing-leads), which the fleet starts again if it
disappears.

Your day is a short loop: the coordinator asks, you answer with one click, it hands out the next
work, the agents report.

The brief each agent starts with tells it to put to you only a decision that only you can make.
A question it puts to its lead is also listed in your Inbox until the lead answers it.

## What you see

The **web board** (`agent-fleet ui`) has your Inbox: each question as a card with buttons.

<img width="430" alt="The web board's Inbox: a question about a pricing page with two options, one marked recommended, and a box for a note" src="docs/images/board-inbox.png">

**Panes** shows the terminals of the coordinator and the leads, and you can type into them
(for agents on the hub's machine).
**Agents** shows who works on what, and who is blocked.

<img width="430" alt="The web board's Panes tab: the coordinator's terminal, with buttons for the two leads" src="docs/images/board-panes-phone.png">

The same fleet is in your terminal too: `agent-fleet tui`
([how to use it](docs/GUIDE.md#watch-and-steer-the-fleet-agent-fleet-tui)).

## Install

You need Rust, [herdr](https://herdr.dev) (the terminal the agents run in), git,
[gh](https://cli.github.com) (signed in) and lsof. Linux and macOS. Keep the clone on `main`:
`self-update` pulls it later.

```sh
git clone https://github.com/kirmalyshev/agent-fleet
cd agent-fleet
cargo install --locked --path .        # puts agent-fleet in ~/.cargo/bin
agent-fleet init                       # this machine's fleet.toml, brief.md and coordinator.md
```

## Quick start

On one machine, with herdr running. The **hub** keeps the record of everything that happens; a
**host** on each machine watches that machine's agents.

```sh
agent-fleet hub &                      # first start writes a token file
agent-fleet host &                     # in a herdr pane; elsewhere add --herdr-socket and --session
agent-fleet ui                         # the web board, in your browser
export AGENT_FLEET_AGENT=agent:laptop/main/me   # outside an agent pane: who you are
cd <checkout of owner/repo>
agent-fleet repo add owner/repo        # connect the repository
agent-fleet coordinator claude         # a coordinator to talk to; run it in a herdr pane
```

The coordinator takes over that terminal: tell it what you want. To start an agent on an issue
yourself, open a second terminal:

```sh
export AGENT_FLEET_AGENT=agent:laptop/main/me   # again: who you are
cd <checkout of owner/repo>
agent-fleet spawn owner/repo#123       # an agent on issue 123
agent-fleet ps                         # what every agent is doing
agent-fleet retire <agent>             # close it and clean up
```

## How it works

One task, from your sentence to the cleaned-up folder:

<img width="500" alt="Six steps: you say what you want; the coordinator hands it out; the agent works in its own folder; someone else approves it; checks pass and the approved commit is merged; the pane is closed and the folder removed" src="docs/images/one-task.png">

The fleet does the routine underneath:

- **A folder of its own for each task.** A git *worktree*: a second checkout on its own branch,
  so agents do not overwrite each other.
- **The agent and the machine are picked** by [your rules](docs/GUIDE.md#how-a-task-is-routed) in
  `fleet.toml`.
- **One owner per task.** A second agent that claims it is refused.
- **Messages with proof of delivery.** One that did not arrive is visible and sent again.
- **Silent agents are noticed.** The host reads why from the screen (a question, an empty quota,
  an error) and tells the lead.
- **Merges are checked.** `agent-fleet merge` takes only the commit that someone other than the
  author approved, and only after the repository's checks pass.
- **It cleans up.** Finished worktrees are removed and leftover processes are tracked down.
  Uncommitted or unpushed work is never silently thrown away.

Every one of these facts is an event in one log on the hub, and every view is computed from it.

## More

- [docs/GUIDE.md](docs/GUIDE.md): the whole manual. Setup and services, wiring the agents, the
  TUI, configuration, routing, roles, the glossary, security and
  [every command](docs/GUIDE.md#commands).
- [docs/PROTOCOL.md](docs/PROTOCOL.md): the spec. Events, the rules the hub enforces, the HTTP
  API, doorbells, presence, spawning, self-update, killing processes.
- [docs/](docs/README.md): the other documents.
- [CONTRIBUTING.md](CONTRIBUTING.md): build, test, the code map and the conventions.
- [SECURITY.md](SECURITY.md): the trust model and how to report a vulnerability.

MIT licensed. See [LICENSE](LICENSE).

If agent-fleet is useful to you, [sponsor its development](https://github.com/sponsors/kirmalyshev).
