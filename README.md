# agent-fleet

Run a team of AI agents. Get the most from your machines. Save your attention.

## The problem

One person can follow a few agents. With ten or more, their questions and stuck terminals pile up
on that person.

<img width="500" alt="Without a fleet, Claude Code, Codex, Cursor, Gemini CLI, Antigravity, Copilot, OpenCode and Devin each wait in their own terminal with a question, a reached limit or a permission prompt, and their questions pile up on you. With agent-fleet, Claude Code, Codex, Antigravity, Devin and Oh My Pi agents report to leads, leads to a coordinator; they answer most questions, and fewer reach you." src="docs/images/bottleneck.gif">

**Start here: [one text to paste into your agent program](docs/START.md)**, whichever you use. It
sets up the fleet for you. [Your first day](docs/FIRST-DAY.md) shows when you need it and what to
say.

## How the team is set up

| Who | Does |
|---|---|
| **You** | Set goals and judge results. |
| **Coordinator** | Hands out tasks and watches the fleet. |
| **Lead** | Carries one goal, or looks after one repository: answers its agents and sees its changes merged. |
| **Agents** | Do one task each and report. |

The leads bring these to you: money, access, anything published in your name, risk to data or to
your work, and, unless your own rules leave it to them, what your users see
([the whole list](docs/FIRST-DAY.md#what-comes-to-you)). The fleet can also look through your
repository and propose improvements, when you ask the coordinator.

## What you see

<img width="900" alt="The web board and a terminal in a short demo: a coordinator, a lead and two agents start, a question about a pricing page arrives in the Inbox and is answered, the task is merged and shown as done, and its worktree is removed" src="docs/images/demo.gif">

A demo with an invented shop: scripts stand in for the agent program and for GitHub; the board,
the fleet and git are real.

`agent-fleet ui` opens the web board in the browser on your computer. Questions for you arrive in
its Inbox.

<img width="900" alt="The web board's Inbox in a browser: a question about a pricing page with two options, one marked recommended, and a second question about release notes" src="docs/images/board-inbox.png">

The Panes tab shows the terminals of the coordinator and the leads, on the hub's machine, and you
can type into them. A window at least 900 px wide shows up to three at once, split side by side or
stacked.

<img width="900" alt="The web board's Panes tab in a browser: the agents as tabs, the terminals of the coordinator and a lead side by side, and the coordinator's question in one line below them" src="docs/images/board-panes-wide.png">

The same board works on a phone.

<img width="260" alt="The Inbox on a phone" src="docs/images/board-inbox-phone.png">

The Stats tab begins with what use the fleet was in the last 7 days, 30 days or in all: time, attention
and space saved, work done,
your decisions, goals. Below, a square each: changes, questions to you, tokens
and disk space cleared, by team or by project; at the end, all of it by name ([what it counts](docs/GUIDE.md#what-the-fleet-did)).

<img width="828" alt="The board's Stats tab in the dark theme, with invented figures of 7 days: six boxes (time saved, attention saved, space freed, work done, your decisions, goals), and under them the changes as a square each, day by day, coloured by team" src="docs/images/stats.png">

The terminal version is `agent-fleet tui`
([guide](docs/GUIDE.md#watch-and-steer-the-fleet-agent-fleet-tui)).

## Install

On an Apple Silicon Mac or x86_64 Linux, with [Homebrew](https://brew.sh):

```sh
brew install kirmalyshev/tap/agent-fleet
cd <checkout of owner/repo>
agent-fleet setup
```

[`setup`](docs/GUIDE.md#install) starts the fleet, connects the repository, starts the coordinator
and opens the board. After a restart of the machine, run it again.

Update it with `brew upgrade agent-fleet`. Anywhere else, or to follow `main` with automatic
updates, [build it from source](docs/START.md#step-2-install).

[Start with the fleet](docs/START.md) has a table of what works with which program, and
[the steps](docs/START.md#steps-for-the-agent) one by one, if you want to do them yourself.

Does a fleet already run, here or on a server? [Use it from Cursor or any other program](docs/USE.md).

It needs Linux or macOS, [herdr](https://herdr.dev), git, a signed-in
[gh](https://cli.github.com), lsof and, to build from source, Rust. The **hub** keeps the fleet's log, and a **host** on each
machine watches that machine's agents.

## Quick start

Tell the coordinator what you want. To start an agent yourself, use a terminal:

```sh
export AGENT_FLEET_AGENT=agent:laptop/main/me   # who you are
cd <checkout of owner/repo>
agent-fleet spawn owner/repo#123       # an agent on issue 123
agent-fleet ps                         # what every agent is doing
agent-fleet retire <agent>             # close it and clean up (yours; an agent asks you first)
```

### The hub on your own server

The hub and its agents run on a server you reach over ssh, and you look at the board on your own
computer. Nothing is installed there, and no port is opened on the server.

- With Cursor or VS Code: open the server over its Remote SSH and run `agent-fleet ui` in the
  editor's terminal. The board opens in your computer's browser.
- With plain ssh: run `agent-fleet ui` on the server. Run the `ssh -N` line it prints on your own
  computer, leave it open, and open the address it prints in that computer's browser.

Over plain ssh, `ui` fills in the user, address and port it can tell; behind NAT it leaves the
address to you. The address it prints in your terminal signs you in, so do not share it. To keep the hub
running after you log out, [run it as a service](docs/GUIDE.md#run-the-hub-and-host-as-services).

## How it works

<img width="500" alt="A pyramid: you, a coordinator, three leads and five agents. You ask for an iOS app for your recipes. The coordinator splits it into App, Server and Release, the leads split those into tasks, and the agents work at the same time, one on a Mac. Each task is reviewed by its lead or another agent; one goes back to be fixed. Finished work joins again on the way up. One question, free or paid, climbs to you and your answer goes down. You get back: the app is ready to try, and the agents are closed." src="docs/images/team.gif">

- Rules in [`fleet.toml`](docs/GUIDE.md#how-a-task-is-routed) pick each task's agent and machine.
- A task has one owner.
- A worktree is a task's own checkout and branch.
- A pull request is merged only at the approved commit, after the checks pass. A repository with no
  check that runs by itself gets [no merge](docs/GUIDE.md#give-a-repository-a-check).
- Setup asks who says yes to a merge. If you do not choose, the fleet asks you every time.
- `agent-fleet tell` records delivery and retries a message that did not arrive.
- The host tells the lead when an agent stops, and why.
- `retire` removes the worktree and stops if it holds uncommitted changes.

## More

- [Guide](docs/GUIDE.md): the manual and [every command](docs/GUIDE.md#commands)
- [Protocol](docs/PROTOCOL.md): the spec
- [Other documents](docs/README.md)
- [The fleet in Russian camp slang](docs/README.blatnoy.ru.md)
- [Contributing](CONTRIBUTING.md)
- [Security](SECURITY.md): trust model and reporting

MIT licensed. See [LICENSE](LICENSE).

If agent-fleet is useful to you, [sponsor its development](https://github.com/sponsors/kirmalyshev).
