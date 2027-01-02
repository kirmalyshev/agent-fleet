# agent-fleet guide

New here? [Start with the fleet](START.md): one text to paste into your agent program, and it sets
everything up. [Your first day](FIRST-DAY.md): when you need the fleet, what to say to it and where
you decide.

agent-fleet helps you run several AI coding agents at the same time. The agents (Claude Code,
Codex, Devin CLI and others) run in [herdr](https://herdr.dev) terminal panes, on one machine or a
few. With five or ten of them at work, it is hard to keep track: which agent works on which
issue, which one has stopped and why, whether two of them do the same work, and what they left
behind. agent-fleet keeps that record for you and acts on it:

- It starts an agent on a GitHub issue, in its own git worktree, with a brief.
- It shows what every agent is doing: working, idle or blocked, on which task and branch.
- It gives each task one owner, so two agents do not take the same issue.
- It delivers messages to agents and records that they arrived.
- It finds stuck agents, hung, orphaned or runaway processes, and forgotten worktrees, and
  tells you or the agent that coordinates the others.

It is for a developer who runs a fleet of coding agents on their own GitHub repositories. One
Rust binary, no runtime. Linux and macOS.

The whole manual: setup, services, wiring the agents, the TUI, configuration, how the fleet
works, roles, the glossary and every command. The [README](../README.md) is the short version.

## What using it looks like

Connect a repository once, then start an agent on an issue. The agent gets a worktree, a herdr
pane, a brief and the issue as its task:

```sh
agent-fleet repo add owner/repo
agent-fleet spawn owner/repo#123       # prints: agent:<host>/<session>/<name> is up (pane …, <worktree>)
```

To run an agent in the repository's own checkout, with a brief you wrote (a release agent, say),
add `--in-place --brief <file>`: no worktree is made, and `retire` closes the pane and leaves the
checkout alone. A `domain-lead` or `root-coordinator` spawn runs there by default — it writes no
code — with `--branch` the opt-out.

Start more, then see the fleet:

```sh
agent-fleet ps                         # every agent: working, idle or blocked, and for how long
agent-fleet tui                        # one screen: questions, goals, agents, tasks, rules, work, health
agent-fleet doctor                     # what needs a look: stuck or hung agents, duplicate work,
                                       # runaway process groups, forgotten worktrees, unpushed commits
agent-fleet doctor --comeback          # if the multiplexer's server ended now, who would come back
```

`doctor` also says which profiles could not start an agent now and why, what would start instead,
whose limits are not known, and when a program's limit windows changed.

One of its first lines says since when this computer has a fleet. That is written down once, in
`fleet-since.json` in the data folder, for every instance under your account: by `setup`, or by the
host at its first start. A restart or an update does not change it; `setup --remove` of the last
instance ends it. A computer whose home folder is shared with another one shares the file too: the
first of the two to start a fleet sets the time for both. What was there before stays
([what the fleet leaves alone](#what-was-there-before-the-fleet)).

When an agent stops on something it cannot clear itself (a question, a full context, an error,
an empty quota), agent-fleet reads its screen, names the cause and sends a message to the agent's
lead, or to the agent you made coordinator. agent-fleet types each message into the recipient's
prompt (a "doorbell"), for example:

```
[fleet host:laptop→lead] QUESTION c-123: c-123: Keep the old API or remove it? (ack …)
```

A hung or orphaned process gets the same kind of message (`HUNG`, `ORPHAN`), with the
`agent-fleet kill` command that stops it safely; an open task that outlives its expected duration
gets a `SLOW` message, first its owner, then its lead and the coordinator. A process group that stays over 50% CPU for
15 minutes while no agent or gate owns it is a `hog` finding with its parent chain; the host
stops it itself only when every member is a proved orphan. You answer agents, send them work and finish
tasks from the CLI, the TUI or the browser board (`agent-fleet ui`):

```sh
agent-fleet tell c-123 FYI owner/repo#123 "keep the old API"
agent-fleet task done task:repo/123
```

Agents run the same commands themselves: they claim tasks, raise blockers, ask you questions
and message each other.

A question from one agent to another (`ASK`, `QUESTION`) waits for an answer, not only for a read:
after 10 minutes the hub rings the agent that owes it once (`STILL-WAITING`, with the command that
answers), and later tells the one who asked, once, why none came (`UNANSWERED`).

**Status:** early (0.1.0). It runs a real fleet every day, but the CLI, the config and the
protocol can still change without notice.

## Prerequisites

- **Rust** (stable, with `cargo`) to build from source. A host that runs `self-update` needs
  `cargo` too. A Homebrew install needs neither.
- **[herdr](https://herdr.dev)**: the agents run in its panes, and the host reads presence from it.
  Or **[Orca](https://orca.dev)** or **tmux** instead, per machine: see [Run on Orca](#run-on-orca)
  and [Run on tmux](#run-on-tmux).
- **git**: worktrees for spawned agents, `self-update`.
- **[gh](https://cli.github.com)**, signed in: `agent-fleet spawn` reads issues with it, and
  `doctor` uses it to find open PRs no agent owns.
- **lsof**: the host's watch tick uses it to tell hung processes from busy ones.

`agent-fleet init` and `agent-fleet doctor` name what of these is missing (git, `gh` and its
sign-in, the multiplexer `fleet.toml` names, `lsof`) and what fixes it; `doctor` does so with no
hub up too. Neither installs or signs in anything.

## Install

The commands are in [Start with the fleet, step 2](START.md#step-2-install): Homebrew, which
installs a release and updates by hand with `brew upgrade agent-fleet`, or a build from source.
There `self-update` later pulls `main` in the same clone and rebuilds, so keep the clone on
`main`. In the service files below, a Homebrew install's program is
`$(brew --prefix)/opt/agent-fleet/bin/agent-fleet` (write the path out), and `PATH` needs
`$(brew --prefix)/bin`. `brew uninstall` removes the program only: stop the hub, the host and their
services first.

`agent-fleet init` writes this machine's `fleet.toml`, `brief.md` and `coordinator.md` into the user config dir
(`~/.config/agent-fleet` on Linux, `instances/<name>` under it for an instance other than
`default`; `AGENT_FLEET_CONFIG_DIR` overrides it). They are the rules
`spawn` uses for every repository: the reference routing a production fleet settled on — devin,
sonnet, haiku, codex, agy and opus profiles chained by fallback, a `label:<profile>` rule pinning
each program, research and review routed to opus, and implementation to the least-loaded of the
implementers — reduced to the programs found on `PATH` (a mention of a missing one resolves down
the fallback chain), and a comment on every key. It also writes `rules.md`, the file for
[your own rules](#your-own-rules-and-the-programs). If `omp` (Oh My Pi) is on `PATH`, `init` adds a
separate `omp` profile. It is the default only when no other supported program is found.
Otherwise use `agent-fleet spawn owner/repo#123 --profile omp`; installing OMP does not change
the other profiles' routing or fallbacks. The target host's herdr must support `agent.start`
with kind `omp` for that spawn to work; tmux starts only claude, codex, devin and agy, so on a tmux host omp
is not a working default, and whether Orca detects it is untested. Cursor's CLI, found as
`cursor-agent`, gets a `cursor` profile in the same way ([Cursor agents](#cursor-agents)). It never overwrites a file. It also
lists your Claude and Codex skills that drive terminals (herdr, tmux, cmux): in a fleet, agents
talk through `agent-fleet tell` and `spawn`, so check that those skills do not tell them to type
into each other's panes. Edit `fleet.toml` for other settings, and write other rules into
`rules.md`.

`agent-fleet setup` does `init` and the rest
([step 3](START.md#step-3-set-the-fleet-up)): the hub and the host in panes of a `fleet hub` and a
`fleet host` workspace, the repository, the coordinator, the board. Run by an agent on a machine
with a screen and not over ssh, it opens the board signed in, once. With herdr, a named fleet
(`--instance`) gets a session of its own name unless `--session` says another: one session takes
one `coordinator`, and `setup` stops before it starts anything in another fleet's. A fleet you
built by hand: give `--session` the first time. Run it again after a restart of
the machine: it starts what is down. `--check` only looks. `--remove` closes the panes `setup` made,
each only while the process it started is proven to be in it (pid and start time), and the
coordinator only after a yes typed in a terminal; the settings, log, token and worktrees stay.
`--guide` prints the steps for an agent that does this for a person, as the installed version does
it: [SETUP-GUIDE.md](SETUP-GUIDE.md).

### Your own rules, and the program's

Every agent starts with the program's text for its role, then your `rules.md`, then the
repository's `.agent-fleet/rules.md`. Write your own rules into `rules.md` in the settings folder:
an upgrade never touches it.

`brief.md` and `coordinator.md` beside it are copies of the program's texts. A copy you never
edited is renewed by the program itself. One you edited stays in full force as it is, and falls
behind with each release: `doctor`, `setup --check`, `init` and `coordinator` say so, and the
coordinator hears of it once for each new text.

```sh
agent-fleet rules                      # what of each copy is yours, and what it lacks; only looks
agent-fleet rules --take               # your parts move to rules.md, the copies are the program's
agent-fleet rules --take --leave-out   # the same, and what your copy lacks stays out for good
agent-fleet rules --undo               # the files before the newest --take are back
agent-fleet rules --undo --all         # those before the first one
```

A part that was ever in a text of the program is the program's; every other one is yours and
moves word for word, with the heading it stood under. Of a part you changed inside you see both:
your words in `rules.md`, and the program's, which come back. Where both speak of one thing,
yours counts: read them against `agent-fleet rules --show coordinator --new`. Every agent reads
`rules.md`, so the parts of your `coordinator.md` stand there under a title that says they are for
the coordinator alone. Write your own rules above those "From your ..." titles: a line at the end
of the file belongs to the last of them.

Nothing is deleted: the old file is kept as `coordinator.md.before-<version>`. Notes you keep in
`brief.md` above a line `--- brief ---` stay there alone, as no agent was ever given them. Agents
started from then on have the new rules, a lead after its next handover, the coordinator after
`agent-fleet coordinator rotate`. Only a person or the coordinator runs `--take` and `--undo`.

A part that is newer than your copy cannot be left out: you never took it out. Neither can what
stands under "Guards" and "Asking the human" in `coordinator.md`. `brief.md` has no such protected
section: any part of it that you took out can be left out. `agent-fleet rules` lists what stays
out, and since when. Edit such a copy again and it is in force as it stands, with those parts,
until the next `--take`.

**Before you go back to an older version**, run `agent-fleet rules --undo --all` if you ever ran
`--take`: an older program does not read `rules.md`, and your own rules would not count.

To keep an edited copy and hear no more of a passage it lacks on purpose:
`agent-fleet doctor --left-out coordinator.md --why "…"` (or `brief.md`) lists each passage your
copy lacks now and records it in `shipped-left-out.json` beside the copy, with who, when and why.
A passage the program adds or words anew is named again. Deleting the file undoes it.
`doctor --left-out` only stops the reminder; `rules --take --leave-out` takes the part out of what
agents are given.

Briefs you wrote yourself (a repository's `.agent-fleet/brief.md`, a standing lead's `brief`) are
no copies: `rules` does not touch them.

## Quick start

[Start with the fleet](START.md#steps-for-the-agent) has every step from nothing to an open board
with a coordinator. Inside a herdr pane, herdr's variables name the socket and the session (in
herdr's default session it sets no `HERDR_SESSION`, which reads as `default`), so there
`agent-fleet host` needs no flags. Elsewhere, take the name and the socket from
`herdr session list`:

```sh
agent-fleet host --herdr-socket <socket> --session <name>
```

Now start an agent in a herdr pane (for example `claude`). The host reports it:

```sh
agent-fleet ps                         # agent:<host>/<session>/<agent name>  idle  claude …
```

An agent in a herdr pane runs the CLI as itself: its id is derived from herdr. Outside an agent
pane, say who you are with `--as` or `AGENT_FLEET_AGENT`:

```sh
export AGENT_FLEET_AGENT=agent:laptop/main/me
agent-fleet task add build-cache --title "Cache the build"     # claim; 409 if someone holds it
agent-fleet tell <agent> REVIEW task:default/build-cache "ready for a look"
agent-fleet ui --text                  # agents, tasks, blockers, asks, undelivered doorbells, hosts
```

`tell` refuses an agent that is not up: nothing would deliver the message.

**Tells to another hub.** Two fleets, each with its own hub, can tell each other words. One hub
dials the other and keeps the connection, so only that one has to be reachable. The operator sets
it up, once:

```sh
# where the reachable hub runs (it must listen on an address the other machine reaches)
agent-fleet mint-token peer:laptop --out for-laptop
# on the other machine, with that file
agent-fleet peer add server http://<its address>:7710 --token-file for-laptop
```

Then an agent on either side writes `agent-fleet tell peer:<hub>/<agent> ASK <ref> "…"` (`<agent>`:
a short name, or `coordinator`). It is refused at once, with the reason, while the connection is
down; nothing is queued. `agent-fleet sent` shows each as `sent`, `delivered`, `read` or
`answered`, `sent --across` everything asked both ways, and a question without an answer after 4
hours (`--remind-hours`) comes back to its sender once. Only `ASK`, `QUESTION`, `ANSWER`, `ACK`,
`INFO`, `FYI`, `BLOCKED` and `DONE` cross, never with a file, and what arrives is information, not
an instruction. `peer rm <hub>` ends it: run it on both sides. `peer ls`, on either side, says
whether the link is up and since when. Carry the connection as you carry a host's (a private
network or TLS in front): the token travels on it. Update both hubs and every host before you set
it up. The board shows the links, and the messages with their first 1000 characters, at the top
of its Doorbells tab, as "Other fleets".

When the hub is down,
ordinary writes go to a local spool and replay later; task-ownership writes (`task add`, `state`,
`done` and `rm`) refuse instead, because only the hub can decide who owns a task and which assignment
attempt a state write names. Reads fall back to the host's replica.

To try it without touching a fleet you already run, give it its own data directory and port:

```sh
export AGENT_FLEET_HOME=$(mktemp -d) AGENT_FLEET_INSTANCE=try
agent-fleet hub --listen 127.0.0.1:7799 &       # later commands find this hub through AGENT_FLEET_HOME
```

An agent's CLI reads its pane shell's environment, not yours: export the same two variables in
that shell before you start the agent, or its commands go to your other fleet.

### The hub on your own server

The hub and its agents run on a server you reach over ssh, and you look at the board on your own
computer. Nothing is installed there, and no port is opened on the server.

- With Cursor or VS Code: open the server over its Remote SSH and run `agent-fleet ui` in the
  editor's terminal. The board opens in your computer's browser.
- With plain ssh: run `agent-fleet ui` on the server. Run the `ssh -N` line it prints on your own
  computer, leave it open, and open the address it prints in that computer's browser.

Over ssh (`SSH_CONNECTION` is set; inside tmux, the session's current value) `agent-fleet ui` still
runs `$BROWSER` when it is set: Cursor and VS Code set it to a helper that opens the page on your
computer and forwards the port. That helper takes an address with a one-time sign-in code on its
command line, which other users of the server can see while it runs. Where the hub runs on that
server and it is Linux, the code is good only for you: their try is refused. On a shared Mac, or
with the hub elsewhere, the short moment stays: whoever uses it first is signed in for good, and
you are not.

The same holds at your own computer's screen. Who is concerned is another user of the same
computer, not people on the network. With the hub on this computer and Linux (not WSL), the code is
good only for you. On a Mac shared with others, or with the hub elsewhere, the short moment stays.
Without `$BROWSER`, or when it fails, `ui` opens no
browser and prints a line such as this and the board's address. It does the same on a Linux server
with no screen (`DISPLAY`, `WAYLAND_DISPLAY` and `BROWSER` unset) and no `SSH_CONNECTION`, as under
herdr run as a service, and leaves the address to you:

```sh
ssh -N -o ExitOnForwardFailure=yes -L 127.0.0.1:7710:127.0.0.1:7710 you@203.0.113.7
```

- The signed-in address is printed only to a person's terminal. Run by an agent, or with a pipe,
  `ui` prints the address without the token. It stays in your terminal's scrollback.
- The address behind NAT is not known, so you fill it in. Through a jump host, or with a name in
  `~/.ssh/config`, use what you type to ssh.
- If the port is taken on your computer, the line fails. Change the first port number and the one
  in the address.
- herdr keeps the `SSH_CONNECTION` it was started with. At the server's own screen,
  `env -u SSH_CONNECTION -u TMUX agent-fleet ui` opens the browser there.

### A new token for the hub

Somebody who signed in to your board (they used your one-time link first, say) holds the hub's
token. With it they can read and type into your agents' panes, so changing it is not enough by
itself: follow the five steps under [A phone](#a-phone), "If somebody else had the phone", in
their order. With no phone paired, the phone files in them are not there. Once the hub has started
with its new token, the old one is refused; open the board again with `agent-fleet ui`.

### A phone

**A paired phone is as good as a shell on the hub's machine**: it types into your agents' panes.
The phone app, **Agent Fleet** on the phone, is not released yet (#1853); this is the hub's side
of it.

1. In the `fleet.toml` of the hub's machine, name the one address the phone will reach: that of
   your own network or VPN.

   ```toml
   [phones]
   listen = "192.168.1.20:7443"
   # name = "home-server"   # what the app calls this hub; else the host name, which the
   #                        # pairing link then shows
   ```

   Add it only once every `agent-fleet` on that machine knows the section: an older one refuses the
   whole file, so take the section out before you roll a machine back.
2. Restart the hub.
3. On the board, on a computer: "Connect a phone" in the side menu. Or in a terminal of your own
   on any machine that reaches the hub: `agent-fleet pair`. Scan the code with the app, or open
   the link on the phone. It pairs one phone, within 10 minutes.
4. `agent-fleet devices` lists the paired phones and when each was last seen. A lost one:
   `agent-fleet devices remove <name>`, which closes its connections at once.

   **If somebody else had the phone, that is not enough.** They could type into your agents' panes,
   so they could have read every token on the hub's machine, paired a phone of their own, copied
   the hub's phone key, and started agents on any machine with a host. Do this in order: what they
   left running can read every secret you make, so it goes first. The hub's data directory is
   `~/.local/share/agent-fleet` on Linux and `~/Library/Application Support/agent-fleet` on a Mac
   (its `instances/<name>` for `--instance <name>`).

   1. Stop the hub.
   2. On the hub's machine and on every machine with a host, look at what ran since the phone was
      lost, and stop what you did not start: agents, other processes, services, cron jobs. If you
      cannot tell what was left on a machine, the new secrets are not safe there either.
   3. In the hub's data directory delete `token`, `phone-key` and `phones.json`. The hub makes a
      new token and key when it starts, and no phone is paired any more.
   4. If there is a `hub-tokens` file there, remove **every** line of it: the hub accepts each
      token that has a line, so minting a new one does not end the old. Then, for each scope you
      use, `agent-fleet mint-token <scope> --out <new file>` (`--out` refuses a file that exists;
      for a named instance add `--instance <name>`).
   5. Start the hub. Give each new token to the machines that used the old one, as you did the
      first time, then restart `agent-fleet host` on every machine, the hub's own included: a host
      reads its token only when it starts. Pair your own phones again with `agent-fleet pair`.

The connection is encrypted end to end and the port answers nobody who does not have the hub's
key. The board's own port stays as it was. A phone has the board and its panes, not the event log,
the state or the numbers. [PROTOCOL.md](PROTOCOL.md#phones) has the wire and every refusal.

## Sessions you started yourself

An agent you already run in your own terminal, your own tmux server included, is not a fleet
agent, but the host sees it. `agent-fleet ps`, the Agents tab of `agent-fleet tui` and the Agents
tab of `agent-fleet ui` list it under `Running outside the fleet`: program, folder, host and for
how long. The fleet sees these, but cannot message, steer or retire them; new work started with
`agent-fleet spawn` is managed.

Detected: a `claude`, `devin`, `codex`, `agy`, `omp` or `cursor-agent` process that no pane of the fleet's
multiplexer holds (the folder is known on Linux only; macOS shows `?`). The host scans 10 s after
it starts and then every 5 minutes, so a session can take a few minutes to appear, and as long to
go once it exits.

## Connect a repository

```sh
cd <checkout of owner/repo>
agent-fleet repo add owner/repo        # or: agent-fleet repo add owner/repo <checkout>
agent-fleet repo ls
agent-fleet repo rm owner/repo
```

`repo add` records the checkout in the machine's `fleet.toml` (`[repos]`). It refuses a directory
that is not a git checkout and a checkout whose `origin` is another repository. The host re-reads
the list at each spawn and scan, so no restart is needed. It lists the repository's own terminal-driving
skills (`.claude/skills`, `.codex/skills`) the same way. `repo add` also writes the
machine's `coordinator.md` if the config dir has none. `repo rm` also ends the repository's
open tasks `canceled` — the record is out of that machine's sight — unless another live host
still serves it; run it as the coordinator so its identity may end every one of them.

Where Claude Code does not trust the checkout for any claude profile of the fleet, `repo add`
says so with the command to type; no claude agent starts there until you answer its question
yourself. A chat's `hand-in` and `follow` say the same of the profile its task would start with.
Where a start was refused for it, that machine's host tells the coordinator once the folder is
trusted, so that it can start the work again.

`agent-fleet host --repo owner/repo=<checkout>` flags still work and merge with this list.
`spawn` and `handoff` route by the target repository's fleet.toml, the file the host reads: its
connected checkout here, or the current checkout when it is that repository. `--repo` flags are
the host's alone, so a target not connected on the machine you spawn from routes by the current
checkout's file, and `spawn` says so.

### A repository's own settings

A repository may have its own `.agent-fleet/fleet.toml`. It is read over the machine's file, key
by key: what the repository's file has counts, and what it leaves out comes from the machine's.
So the file can be short. With this in the machine's file:

```toml
brief = "brief.md"
max_load_per_core = 2.0

[profiles.sonnet]
kind = "claude"
prefix = "s-"

[[rules]]
profile = "sonnet"
```

and this in the repository's:

```toml
max_load_per_core = 1.0
```

a spawn for that repository has the machine's brief, profile and rule, and its own limit of 1.0.

Two things go another way. The machine's `[merge.repos."owner/repo"]` section goes over both
files. And a value that would loosen a check or a protection is not taken: another `gate` over
one that is set, say. `doctor` names such a value, and `agent-fleet repo rules` prints every value
that this reading changed in your connected repositories, and from which file it now comes. It
changes nothing ([PROTOCOL](PROTOCOL.md#fleettoml-per-key) has the whole rule).

A repository with merge settings of its own needs the `gate` among them: one that stands only under
the machine's `[merge]` runs there too, but does not stand for missing
[required checks](#give-a-repository-a-check).

A file that leaves lines out needs this version or a newer one on every machine that reads it.
Version 0.1.10 and older take nothing from the machine's file for such a repository: see
[before you go back](#before-you-go-back-to-an-older-version).

### A repository with no forge

A repository that is only a git remote, with no pull requests and no issues, is connected with
`--no-forge`, under a two-part name you choose, on every machine that serves it:

```sh
agent-fleet repo add team/app <checkout> --no-forge    # or: agent-fleet setup --no-forge
```

That writes into the machine's `fleet.toml`:

```toml
[forge."team/app"]
kind = "none"          # "github" is what an address of github.com says by itself
```

Without the flag an `origin` that is not on github.com is refused; `setup` asks a person instead.
No other forge is known yet. `repo rm` removes the entry with the repository; to change what a
connected one is, edit the entry. Start work with `spawn team/app --title "..."`. A worker pushes
its branch and reports `tell DONE` with the branch and the head's sha; its lead reviews that sha
and merges exactly it with git. `tell READY`, `verdict`, `reviewer`, `review-posted`, `merge` and
`spawn team/app#1` refuse. `gh` is never asked about it, so nothing is proven merged by a pull
request: a worktree goes once its commits are on a remote, and one with commits on no remote is
kept until they are pushed.

With no entry, `gh` is asked about a repository only when its checkout's `origin` is a github.com
address; what proves work safe to delete reads the `origin` of the tree itself. A machine with no
checkout of it asks GitHub for everything that deletes nothing, so give that machine the entry
too. A build from before this setting refuses a fleet.toml with this table: use `--no-forge` only once
the hub and every host run one that knows it, and remove the table before you roll a machine back.

### Connect a repository on a server of its own

```
agent-fleet repo add team/app ~/code/app --forge gitlab --url https://git.example.com/team/app --required-job check
```

`--forge` is `gitlab`, `onedev` or `none`. On a terminal what you leave out is asked, for an
`origin` that is not on GitHub. It writes `[forge."team/app"]`, names a token's file of its own
under the config folder, and asks the server at once, as `doctor` does. The token is never typed
into the fleet: it prints the command that writes the file, for your own terminal and not an
agent's chat. An entry that is there is not written over; `required_jobs` alone is added to one that
has none.

`agent-fleet setup` takes `--forge`, `--url` and `--required-job` too, asks for the first two on a
terminal, and ends by saying what still stands between the fleet and the server.

A Developer's token on GitLab merges only if the main branch lets Developers push, which opens it to
every Developer of the project; a Maintainer's works with the usual protection, and can also change
the project's settings. The workers' own `git push` of their branches uses your git credentials, not
this token.

### A repository on OneDev

The fleet lists its pull requests (`dev prs`, with their conflicts and builds, each parameter set
of a job on its own), and agents open, review, judge and merge them (below). In the machine's
`fleet.toml`:

```toml
[forge."team/app"]
kind = "onedev"
url = "https://git.example.org/team/app"   # the server and the project's path
token_file = "~/.config/agent-fleet/onedev-token"
required_jobs = ["check"]   # what a merge wants green; without it nothing is merged
```

`token_file` holds one access token of the account the fleet acts as, and nothing else; keep it
`chmod 600`. The token is sent to that server only, never over `http://` to another machine.
`agent-fleet doctor` says whether the server answers, the token signs in and the project is there.
`agent-fleet dev prs` lists your pull requests there, and `dev agents` shows them beside your agents,
once the checkout is in `[repos]` under the same name (`"team/app" = "/path/to/checkout"`). Both only read.

Two commands write there, both under the token's account:

- `agent-fleet pr open team/app --title "..." [--body-file f] [--base branch]`, run in the worktree
  of the branch: the branch must be pushed, with the server at your commit. A branch that already
  has an open pull request gets that one back, not a second.
- `agent-fleet pr comment team/app 3 [--body-file f]`, the text from the file or stdin, with the
  agent's name under it.

A write is never sent twice: where the answer is lost, the server is asked whether it arrived. On a
GitHub repository both refuse; use `gh`.

A pull request there is written `team/app#pr3`: `team/app#3` is an issue. A spawned agent's brief
says so. Its `READY` and its review go as on GitHub, with two differences: a `READY` and a verdict
are taken only at the head the pull request has now, and the account of the token must be able to
read the project's code. No command reads an issue's or a pull request's text there, so a reviewer works from the commits.

`agent-fleet merge team/app#pr3 <sha>` merges one pull request at a time (no `--batch`), and only
with a merge commit: a pull request set to squash or rebase is refused. Set its strategy to Create
Merge Commit (for new ones: the project's settings, Pull Request, Default Merge Strategy). It takes
the server's preview commit of the merge, whose two parents have to be the base as it is and the
reviewed head, and pushes it to the base branch, never by force: that one ref, with no hook of the
checkout, no tag or submodule along and no credential helper. A commit pushed to the branch in the
last moment does not land, and the merge says so. Before that:

- every job of `required_jobs` has a green build of that commit, each parameter set of it, and every
  other build of the commit is green too; a build not run, running or cancelled refuses;
- the `[merge] gate` runs on that commit: the one the base branch's fleet.toml names, else the
  machine's;
- a submodule pin the merge moves needs `--allow-pin-rewind=<reason>`; `[merge] label_checks` refuse.

`required_jobs` is your word: OneDev keeps the required jobs in its branch protection, which only an
account that manages the project may read, so the two are not compared. The server's own rules
still hold at the push, and its refusal is shown as it words it; a branch that requires a review
is merged by a person. A fleet older than this one ignores `required_jobs` and merges nothing there.

### A repository on GitLab

`dev prs` lists its open merge requests with their conflicts and jobs, and agents open, review and
judge them as on OneDev above: `pr open` and `pr comment`, `group/app#pr3` for the merge request
(`group/app#3` is an issue), a `READY` and a verdict at the head it has now. A line of a comment or a description that starts with `/`
is sent with a `\` before it, since GitLab would run it as a command of the token's account.

```toml
[forge."group/app"]
kind = "gitlab"
url = "https://gitlab.example.org/group/app"   # the server and the project's path
token_file = "~/.config/agent-fleet/gitlab-token"
```

To read, the token needs the scope `read_api` and at least the role Reporter; to open and comment,
the scope `api` and at least the role Developer. `token_file` is read as for
OneDev above, `agent-fleet doctor` checks it, and it names what a merge by the fleet will not do as
the project is set: required squash, fast-forward only, merge trains. A job that failed reads as
red even where its pipeline passes without it (`allow_failure`); a manual job nobody started, and
that the pipeline does not wait for, is left out. A commit with 100 builds or more shows no checks. A merge request from a fork shows no checks. A
GitLab served under a sub-path (`https://host/gitlab/...`) is not supported: the whole path of the
`url` is read as the project's.

`agent-fleet merge group/app#pr3 <sha>` merges one at a time, as on OneDev above (the server's
preview commit, the gate, one push without force), with what GitLab needs on top:

- `required_jobs` in the `[forge."group/app"]` entry; a matrix or parallel job is named without
  its part (`check`). GitLab builds the head, not the merge, so **the branch has to hold its base**.
- Every job of every pipeline of the head has to have succeeded, the last try of each; one that
  failed, runs or was skipped refuses, and so does a head with no job.
- Refused: a merge request from a fork, squash (required, or ticked on it), fast-forward only,
  merge trains, `--batch`, and anything GitLab itself says is in the way (draft, open threads,
  missing approvals): a push would not ask it.
- The token (scope `api`) needs no more than to be allowed to push to the base. A protected branch
  lets Maintainers by default; where it lets Developers push, a Developer's token is enough.

**Which pull requests the fleet watches** is a setting per repository, in the machine's
`fleet.toml` only:

```toml
[watch_prs]
"owner/repo" = "all"   # or "ours", the default
```

Under `"ours"` a PR is watched when the machine's `gh` account wrote it, or when its head branch is
a branch of this repository that an agent of this fleet holds. Every other open PR wakes nobody, and
`doctor --apply` and the host never close it. A repository without the setting is `"ours"`; slugs
compare without case. It covers `coordinator tick` and the `orphan-pr` check; `dev prs` lists your
own PRs and `dev agents` the PRs on your agents' branches whatever it says. A build from before the
setting refuses a fleet.toml with this table: add it only after the hub and every host run one that
knows it, and remove it before you roll a machine back.

**Retiring finished agents** (`[idle] auto_retire`, on by default) can be set per repository in
the machine's `fleet.toml`:

```toml
[idle.repos]
"owner/repo" = { auto_retire = true }
"owner/*" = { auto_retire = false }
```

An exact name wins over an owner pattern, and an entry wins over `[idle] auto_retire` and over the
repository's own fleet.toml. A bad entry turns the retire off for every repository, and `doctor`
names it; [the protocol](PROTOCOL.md) has the full order. A build from before this setting refuses
a fleet.toml with this table: add the lines only once the hub and every host run a version that
knows them, and remove them before you roll a machine back.

An agent whose pull request is open and only waits, for a release for example, may go too: when all
of its work is pushed to it, its `READY` stands at that head, and an open task nobody holds links
the pull request and says what it waits for:

```sh
agent-fleet task add 7-release --queued --url https://github.com/owner/repo/pull/7 --title "merge after the release"
agent-fleet block 7-release "every host runs 0.1.16"
```

A `retire` that is refused names what is missing. The pull request and its branch stay as they are.
Once nothing holds the task any more, its lead is told `UNBLOCKED` and gives it to somebody.

Try a route without starting anything: `agent-fleet spawn owner/repo#123 --dry-run`. The
keys are explained in [docs/fleet.example.toml](fleet.example.toml).

### Clean up worktrees

```sh
agent-fleet dev ls                        # every connected repo; --repo owner/repo for one
agent-fleet dev clean                     # retires the finished worktrees and deletes their branches
agent-fleet dev prune                     # free the slots of deleted worktrees (the host's sweep does it too)
```

![What piles up (worktrees, dev slots, simulators, orphan processes, merged branches) and who cleans it: retire removes an agent's worktree, the host's watch stops orphans and reports simulators, dev clean retires finished worktrees with their dev slots and branches; below the disk floor a host takes no spawns](images/cleanup.gif)

`clean` refuses when the fleet state cannot be read. A worktree whose spawn marker names an agent the
state does not know is kept until the marker is over 25 h old and no instance on this machine knows
the agent; an instance that cannot be read keeps it, and is named.

`ls` covers the connected repositories, the checkouts the host reports, and the one you are in.
`clean` covers the connected ones, and the one you are in when a person runs it, not an agent.
A local branch is finished when its tip is the head of one of your merged or closed PRs, is in the
default branch, or is in `origin/<branch>`. A tip on no remote that is behind the head of a merged PR
of that branch (commits added on GitHub after the last push) is finished too. After a `git fetch` that
failed, only a PR proves a branch finished: what was last heard of `origin` is no proof that the work
is there still. A branch with an open
PR, anyone's, or with commits nowhere else, is never deleted. When the list of PRs cannot be had
(`gh` fails, or 1000 or more are open, so the list may be cut short), no branch counts as finished,
and one line says so; the next `clean` that gets the list takes them. The same holds for a
repository not known to be on GitHub. In one with `[forge."owner/repo"] kind = "none"` a branch is
finished only when its work is in the default branch: `origin`'s, or with no `origin` the local
`main` or `master`. A finished PR retires a worktree at once; any other goes by the idle rule below.
Neither takes the main checkout, the one you are in, a locked one (but for the fleet's own lock of
an agent that is gone, below), one an agent works in (by the fleet's log, the same rule as `doctor`'s
`forgotten`), or one with uncommitted files (but for a tree nobody owns whose files the default
branch all has, below), or one a person answered "keep" for. Processes left in a worktree it retires are stopped
first (TERM, then KILL after 5 s); `ls` lists them, pid and command. A process an
agent program runs, a herdr pane and your own shell are never stopped: one of those in a worktree
keeps it; when the working directories of processes cannot be read (no `/proc`, no `lsof`), every
worktree is kept. It never unlocks a worktree: a lock whose pid is gone is called stale, with its
`git worktree unlock` command. `ls` also shows each worktree's dev slot, ports and running
services. A worktree goes as the TUI's `x` removes it: by the repository's retire script, the one
`agent-fleet retire` runs (the `retire` key, else `.agent-fleet/retire.sh`); with neither, by
`.agent-fleet/hook retire <path>`; with none, by `git worktree remove`, forced only for a tree
with submodules that are clean and pushed. A script runs for at most 5 minutes and gets no
`--decide`; only it removes the tree, and one that fails, runs too long, may not run or leaves the
tree keeps it and its branch, and one line says why (#2034); after one that ran too long the
repository's other trees wait for the next run. Without a script `clean` runs
`dev down --release` for a worktree before it removes it; with one the slot is freed once the
tree is gone. An idle tree (below) goes the same way, in the disk sweep too. `gh` (`AGENT_FLEET_GH`) reads the
PRs, two `gh pr list` per repository: yours, and the open ones of anyone.

While an agent is up or held, its linked worktree carries a git lock, `agent-fleet: <agent> is up`,
put on by the host's scan: `git worktree remove`, also with one `--force`, refuses it from any
tool. The fleet touches only a lock with that reason. Its own removals (retire, the sweeps,
`clean`) lift it once their proofs pass; on a tree the fleet did not make, or one gone from disk,
the scan lifts it once the agent is proven gone. A tree the agent added with its own command is
not locked: the agent removes it itself. When the tree of an up agent vanishes anyway
(`rm -rf`), its lead is told at once.

### What was there before the fleet

A worktree or a running program that was on the computer before the fleet stays until you say yes:
the fleet neither removes the one nor stops the other by itself.

- **A worktree** counts by when it was made, not by when it was last used: the earliest of the birth
  of git's folder for it, that folder's `commondir` and its first reflog entry. One the fleet or an
  agent of it made is the fleet's, whatever its times say: a record from its making stands beside it.
  An agent that takes over a worktree of yours does not make it the fleet's.
- **A program** counts by its start, and one that started within 10 seconds of the line counts as
  older. After a restart of the computer your programs are new ones, and the rules for new ones hold.
- **Clones and folders in the temporary folders** and in Claude's scratchpads count by their birth. On a
  Mac one that keeps an older date, as unpacked files do, counts as born then, so it may stay.
- An age nobody can read counts as older.
- Build output and caches go as before, also in an old worktree: they can be made again.

No agent is asked about such a worktree, and none can remove it with the fleet's commands, also when
an agent took it over. You are asked about them once: on one card for the projects connected from the
start, 3 days after the fleet began here at the earliest, and on one card for each project you connect
later, 3 days after that. For each card:

- It names every old worktree that nobody has used for 3 days, with all its commits pushed, no
  uncommitted work, no program in it and no lock on it. The board shows the first three by name; "and N more" opens
  every path.
- **Delete** is for the worktrees of that card and no other. The host looks at each again right before
  it goes. One used or changed since the card, or that you locked with `git worktree lock`, stays, and the coordinator and `agent-fleet doctor` say which and
  why. An edited `.env` counts; a file edited in place inside an ignored folder is not seen. The files git
  ignores, such as `.env`, go with the folder; the branch stays.
- **A project with a cleanup script of its own** (`retire` in `fleet.toml`, `.agent-fleet/retire.sh` or
  `.agent-fleet/hook`): that script removes the worktree and may remove more, such as the branch. The card
  names the project. When the script is another one by the time you answer, the worktree stays.
- **Keep**, or no answer: nothing goes, and you are not asked about them again.
- **An answer in your own words deletes nothing**, also "Delete" typed by hand: only the option itself
  does. The coordinator gets your words with the paths, and tells you so. The card
  stays in the Inbox for 30 days, where you can change the answer to the option.
- While the host is cut off from the hub it deletes nothing, and goes on when it is back.
- A changed answer counts: Keep stops a removal that is under way, and what still stands stays.
- One that was not ready that day, say with a commit not pushed, is on no card, ever. It stays, and
  `doctor` says how many there are.

![The card about the old worktrees, opened: every path, Keep and Delete](images/old-worktrees-card.png)

You remove one yourself with `git worktree remove <path>`: git keeps one with uncommitted work, but
deletes the files it ignores, such as `.env`. `agent-fleet dev clean` leaves old ones and names them.
The card and your answer are in `old-trees.json` in the host's data folder. When that file cannot be
read nothing goes and nobody asks again; `doctor` names it. The card of a project you connected later
has a file of its own, in `old-trees/` beside `fleet-since.json`; one that cannot be read stops that
project alone.

**Since when a project is connected** is in `repos-since.json`, beside `fleet-since.json` and for every
instance. What was in a project before you connected it counts as from before the fleet: its worktrees,
and a program that started in its folder. A project you disconnect and connect again counts from the
second time, and is not asked about twice; one on a disk that is not mounted keeps its time. While that
file cannot be read the fleet deletes no worktree it has no record of making, asks about none and stops
no program by itself, an agent's neither; `doctor` says so, and `agent-fleet setup` begins it anew, with
all that is there then counted as older.

**A fleet from before this rule** (its `doctor` line reads "no record of when the fleet started
here") does not know what was there before it. There nothing is protected by its age: the 3 days hold
for every worktree, but for those that were in a project before you connect it from now on.
`git worktree lock` keeps one.

**When the file cannot be read**, everything counts as older: no worktree is deleted and no program
stopped, only build output, caches and the temporary files of retired agents still go. One card says
so. `agent-fleet setup` is the way out: from then on what is there stays, and what comes later is
cleaned up again.

### Worktrees nobody owns

In a connected repository a linked worktree nobody owns goes once it has been idle for 3 days,
whoever made it and whatever its branch. Connected is what `[repos]` or a `host --repo` flag of any
instance on this machine names. In every other repository, one you took away with `repo rm` too, the
host removes only what the fleet or its agent made, by the record of its making, and asks nobody
about the rest. While the list of connected repositories cannot be read, it removes no worktree at
all. The disk sweep and `dev clean` share this one rule. The disk sweep takes one without a
branch in a temporary folder, and any in Claude's scratch folder, after 6 hours already, under the
same proofs of its work. All of these must hold, and one that fails or cannot be read keeps the tree:

- no instance on this machine knows an owner: no agent in it, no spawn or retire naming it, no
  attributed or marked agent that is not proven gone (a dead owner still on record is one);
- no process has its cwd, an open file or a mapped one in it, or names it on its command line;
- it is not locked (the fleet's own lock of an agent that is gone does not count), and is not the main checkout, a connected repository's checkout or the clone
  `agent-fleet` updates itself from, even when that is a linked worktree;
- no other worktree of the repository lies below it (the inner one goes first, by this rule);
- nobody answered "keep" for it on the [card about it](PROTOCOL.md), to any instance on this machine;
- it is clean, every commit is on a remote (or heads a closed PR), and so is every commit of a
  repository nested in it. Changed and new files do no harm when the remote's default branch, as
  last fetched, has each of them as it is here, in its newest commit or in one of its own since the
  tree's base (at most 200 back), and lacks each file deleted here. A link or a submodule that
  differs keeps the tree, and so does a file that only the newer `.gitignore` ignores. The files are
  put back to the last commit right before the removal, and the host's log says how many there were;
- nobody worked in it for 3 days, by the latest of its creation, its root directory's mtime, its
  `HEAD`'s and its last reflog entry. A `git status`, a fetch or `git gc` changes none of these.

The whole directory goes, ignored files such as `.env` included; the branch stays (`dev clean`
deletes it when it is finished). That holds for a tree with changed files the default branch has too,
and for it no card asks first: what its last commit's own `.gitignore` files ignore (an `.env`,
caches) goes with it. The host's log and the sweep's report name the ignored files with a secret's
name (`.env`, `*.pem`, `*.key` and the like), the notes (`*.md`) and the pictures and recordings
(`*.png`, `*.pdf`, `*.mp4` and the like) that were only in the tree, differed from the checkout's or
could not be compared: 20 at most, and never what is in them. Notes and pictures in caches and built
folders are left out. `dev ls` says `keep: goes in <time>` for a tree only the idle time
keeps. A tree with any other uncommitted or unpushed work is never removed: `dev ls` and the sweep name it
with its size and the reason. So is one with a change `git status` does not show, as git was told
not to look at the file (`git update-index --assume-unchanged` or `--skip-worktree`); a file a
sparse checkout left out is no change. A process whose files cannot be read (the fleet's own daemons,
`ssh-agent`) keeps a tree only when its command line names it; the removal then logs those pids.

### Give a repository a check

`agent-fleet merge` merges a pull request only when something proved its head: the checks that the
repository requires on GitHub, or a gate of its own. A repository with neither gets no merge from
the fleet, also with your yes. Add one of the two:

- **A required check on GitHub.** The repository needs a workflow that runs its tests on pull
  requests. Then, on GitHub: Settings, Rules, Rulesets, New branch ruleset. Set it to active, take
  the default branch as its target, turn on "Require status checks to pass" and add the job by its
  name. GitHub offers this for public repositories, and for private ones on a paid plan.
- **A gate of its own**, a script in the repository that builds and tests; one that fails stops the
  merge. It runs from the default branch, in a separate copy of it, and gets the commit to judge as
  `$1`: it merges that commit there and runs the tests. Name it in the `fleet.toml` of the machine
  that merges:

  ```toml
  [merge.repos."owner/repo"]
  gate = "scripts/merge-gate.sh"
  ```

You need not write the workflow or the script yourself: ask the coordinator for it. Turning the
rule on at GitHub, or naming the gate in `fleet.toml`, is yours.

### A repository's own scripts

A connected repository can hand the fleet its own scripts by their place, with no
`fleet.toml`:

| File | Used when | Runs |
|---|---|---|
| `.agent-fleet/ready.sh` | no `ready` key applies | in a new worktree, `$1` the worktree |
| `.agent-fleet/retire.sh` | no `retire` key applies | on retire, `$1` the worktree; not on a closed pane |
| `.agent-fleet/clean.sh` | no `[sweep] clean` is committed | in the main checkout, once a day and when the disk is short |
| `.agent-fleet/left.sh` | no `[sweep] left` is committed | in the main checkout, after the daily `clean` |

Before these, the host fast-forwards a connected checkout that is only behind its default
branch, so a script merged since runs. It does so only on the default branch, with nothing
uncommitted or untracked, no stash but one whose words name another branch (git keeps one stash
list for all worktrees of a repository), no commit ahead, no rebase, merge or bisect stopped, and
no process working in it. Else it leaves the checkout and tells the repository's lead once a head.

`agent-fleet repo check [owner/repo]` says what is known of four jobs: prepare a new worktree,
clean up after a worktree, clean leftovers, list what is left. For each it names the command the
fleet uses (a key of `fleet.toml` or the script), or says why it cannot be used (the line has a
`!`), or that it is still the unedited sample. "Not known" means that the fleet
uses no command for the job, and what it does without: the repository may have one all the same,
in a Makefile or its package scripts, and `repo sample` has an agent look. A `clean` of `./dev` is
the one command it looks for itself, and names as not used. `repo ls` says it in a
word, and `repo add` prints the same lines. It runs none of them.
It also takes the checkout you stand in, so a repository a host serves through `--repo` alone is
checked from its checkout.
Where the repository's `./dev`, or a script of the checkout it `exec`s, has `clean`, it also warns of a `.agent-fleet/*.sh` over 30 lines
with no `# agent-fleet:accepted <where>` line: such a script may repeat that tool. The scripts only wrap the repository's own tools.
`agent-fleet repo sample [owner/repo]` has one of your agents set the repository up: it finds how the
project is prepared, tested and cleaned, has the fleet use those commands, and tries them in a clone of its
own. You get one pull request, and nothing in the project changes before it is merged. A command the agent did
not run is not switched on: it stands there as a suggestion. It is an ordinary agent on your AI plan: its brief
asks this of it, and nothing holds it to that. Its worktree is prepared like any other, so the
repository's own `ready` runs before this agent. The command says which program and profile it starts and asks
once (`--yes` without a terminal); a second call names the agent that is at it. `repo check` reports a
`.agent-fleet/*.sh` that the default branch lacks and that carries no `# agent-fleet:accepted <where>` line.

With no agent, `agent-fleet repo sample --write` puts the missing ones into the checkout you stand in, as
samples that delete nothing: the fleet uses one only once its `agent-fleet:sample` line is gone
and it is committed. `repo sample --print brief` is the text such an agent gets.

On the board, the Hosts tab lists the repositories the hosts serve, each with **Set up cleanup…**:
it asks first, then sends the coordinator one task to start such an agent. The line names the agent
while it is there, and offers again when it is gone.

| Script | Without it |
|---|---|
| `ready.sh` | a new worktree gets nothing prepared (dependencies, env files) |
| `retire.sh` | only the folder goes; databases, containers and ports stay |
| `clean.sh` | the repository's own leftovers are never cleaned |
| `left.sh` | the fleet cannot say what stayed behind |

Only the executable copy committed on the default branch (`origin/HEAD`), unmodified and inside
the checkout, runs, read from the main checkout: keep it on its default branch. A `retire.sh`
that does not qualify, or cannot start, refuses the retire: a retire never removes the tree
without it. The scripts get the host process's `PATH`.

Before it runs a retire script the fleet saves uncommitted changes as a patch
([where](#where-saved-changes-are)), or refuses the tree. It also refuses a repository inside it
(also in an ignored directory) or a submodule with unpushed work, whether the script is found by its
place or named by `retire`. Before a `retire.sh` found by its place it also refuses a locked
worktree and commits on no branch. Before either it refuses a tree an agent or a shell stands in (a
login shell, or one started with no arguments). The script has to see to the rest itself: judge any
other process in the tree (an editor, a command somebody runs there), stop the processes it started,
drop its databases and containers, and remove the worktree.

A reviewer's worktree can stand in a clone of one repository and hold a commit of another, the one
it reviewed. When that other repository's remote shows the commit, no script of the clone is asked
about the worktree: it looks for the commit in its own repository and would refuse. The fleet's own
checks decide, as with no script: nothing uncommitted, no process in it, no lock. The fleet then
looks at docker for what the clone's `ready` may have made. A running container that has a folder of
the worktree mounted keeps it, and the reason gives the `docker stop` to run. A stopped one, or one
that only compose's label ties to the worktree, is named in the answer and stays as it is. Without
docker there is nothing to look for; a docker that is there and does not answer keeps the worktree
until the next pass. No look finds a database on a shared server or a volume: the answer says that
one may remain. The TUI's `x`, `dev clean` for a finished branch and the card about old worktrees
still run the clone's script.

With no script, `retire` of a down agent also closes a shell left standing in its tree, as a herdr
restart leaves one, on the proof the sweep asks below: a pane no agent runs in, in the tree's own
window labelled for that agent or for the tree's directory, its shell idle, and nothing typed into
it since the agent ended. A typing time that cannot be told keeps it.

`clean.sh`, or `[sweep] clean` (e.g. `[".agent-fleet/clean.sh"]`) in the
`.agent-fleet/fleet.toml` committed on the default branch, is the repository's own cleanup
(never the machine's, never an uncommitted edit — a changed `fleet.toml` or argv[0] is
skipped). A committed `fleet.toml` with other keys is read over the machine's file,
[key by key](#a-repositorys-own-settings). Once a day,
and on a disk-pressure sweep at most once every 30 minutes, the host runs it in the main checkout,
with `AGENT_FLEET_CLEAN=daily` or `pressure`, so a script can drop caches only when the disk is
short —
argv only, no shell, 15-minute limit — and reports each exit status and the GB freed in
`sweep-last.json`; the one-line notice carries the total freed. A skipped, failing or hanging
command is one deduplicated BLOCKED tell, not retried inside the sweep.

Below the disk floor the host does not wait for a script: it deletes build output, compiler
caches and retired agents' scratch, and on a Mac, while still short, these caches of tools,
which fill again by themselves: CocoaPods, Homebrew downloads, Yarn, Go build, node-gyp,
SwiftPM, pip, pnpm, pre-commit, npm, the Simulator's caches and Xcode's ModuleCache. Each only
at its default place, and only while nothing has a file in it open. It leaves the Simulator's
caches while a simulator is booted or Xcode runs, the ModuleCache while Xcode runs, and both
when it cannot tell. It takes no browser, model or simulator device. A script has no need to ask a person to free these by hand. What is still
kept goes to the coordinator, unique work first. A retired agent's scratch folder with a file named
`keep` at its top, in a `scratchpad` in it or in a folder above one stays, and so does one the host
cannot look all through. With such a `keep` seen in it, the floor also takes no cargo target from
the folder of an agent that is not retired.

With `[sweep] docker_untagged = true` in the machine's `fleet.toml` (off unless set), every due
sweep on a host with a local Docker daemon also removes untagged images that
BuildKit built, that no container, running or stopped, uses, and that the host has seen untagged
for 24 hours. An image's own creation time does not count alone: a build wholly from the cache
makes a new image with an old one. It never forces a removal, never
takes an image's parents with it, and touches no tagged image and no volume. Any other old
untagged image (one from `docker commit` or the classic builder) stays and is reported with its
size. Without the key nothing is removed, the 24 hours are counted all the same, and at most
once a day the report says in one line how many would go, their size at most and the key; and
what cannot be read or written is then not reported.

Under disk pressure the sweep also looks directly in the temp folders. It takes an old folder there
only when proven git clones and worktrees are all it holds. No name says whose a file is, so
everything else stays, and small ones are one line on the board and in the coordinator's card:
"Small files and folders left loose in a temp folder", with how many they are and their size
together.

Where a folder lies in memory (a `/tmp` that is a tmpfs, on Linux), its size is said as
memory in the sweep's report, the floor card, `doctor` and a retire's answer, and what goes from
it is summed apart, not as freed disk.

To see what cleanup removed directly in a temp folder (`/tmp`, and on Linux `$TMPDIR`), look on
that machine in `removed-from-temp.jsonl` in the host's data dir. It keeps 90 days: when, the path,
the size, and for each git clone or worktree its repository and commit, so that you can fetch it
again. For example `grep try-17 ~/.local/share/agent-fleet/removed-from-temp.jsonl`. `gone` means
all of it went; `partly` names what went and where the rest is. This file is not sent to the hub.
A rest that a removal left half deleted is removed by a later pass, unless something in it is new or
changed since; then it stays and is named.
The answer to `agent-fleet sweep` is: it lists by path what that sweep removed and kept, and the
hub's log keeps it.

A due sweep also removes what a cut-off fetch left in a connected repository: the `tmp_pack_*`,
`tmp_idx_*` and `tmp_rev_*` files in `objects/pack` that no process has open and nothing wrote
into for 24 hours. It runs no `git gc` or `git prune`.

A clean runs while agents work, so it must refuse for itself what is not rubbish: a tree an agent
or a person is in, uncommitted or unpushed work, and whatever belongs to a worktree that is still
there.

`left.sh`, or `[sweep] left`, only lists: one line for each thing that belongs to no existing
worktree, as `<bytes or -> <name>`. It deletes nothing, runs under the limits of `clean`, and one
that fails proves nothing.

The daily run is a day apart for each repository; a host's first one waits between 5 and 65
minutes, by host and repository, and none starts while an agent is being started on that host.
It offers a cleanup only on proof: `clean` fails (`fails`), `left` still lists something after it
(`leftovers`), or there is a `retire` and no `clean` and `left` lists something (`leftovers`, the
card says that things stay there that belong to no worktree), or there is neither `clean` nor
`retire` and `left` lists something or the sweep keeps a finished tree for files it cannot read
(`missing`). Two daily runs in a row raise one card
on the Inbox, "Have an agent set it up" or "No"; on a yes the coordinator starts that
agent with `repo sample`. A repository has one card open at a time, a "No" is not asked again while
it stays so, and seven good days take an open card back and let a later break be asked again.

Every removal of a worktree also looks at the files git was told not to look at
(`git update-index --assume-unchanged` or `--skip-worktree`). A change in one is shown and stashed
like any other. After `--decide=delete` the tree goes, but what `git status` did not show is saved
as a patch first, and the answer names the files and the patch; where that patch cannot be made the
tree stays. Nothing removes a saved patch.

A saved patch begins with a line naming the tree it came from (`git apply` skips it). A retire
that finds the tree already gone names the patches with its line, written since the spawn, and a
commits patch under the tree's or branch's name.

A due sweep also retires a dead agent's own worktree (`[sweep] dead_tree_after`, default
`"6h"`, in the machine's `fleet.toml`): one the fleet made, whose agent has been down that
long and not come back, with no commit on no remote — or its tip the head of a merged or
closed PR, or behind a merged one of its branch — and nothing rooted in it but the idle shell of a
pane no agent runs in: a pane known by its agent's name, or in the tree's own window labelled for
that agent or for the tree's directory, with nothing typed into its terminal since the agent
ended (for an agent that never came up, since its spawn; once the log has forgotten the agent, a
day after it went down: nothing typed in the last day). A tree a
spawn's unanswered `worktree.create` left behind counts as that agent's for a day.
The pane is closed, uncommitted changes are stashed as a patch under the data dir
(`retired-patches`, or the `retire_patches` override), the tree is retired like
`retire --worktree`, the report names the ignored files that went with it
([which](#where-saved-changes-are)), and a stale spawn record of the gone agent is resolved failed so it no
longer blocks a retire of the path. Every removal and every kept tree — with the reason — is
a line in `sweep-last.json`. The sweep's INFO is one line: the GB freed plus at most the
three largest fresh kept items selected for a tell, each with the stable reason it stayed,
and it is sent when the sweep freed at least 0.1 GB or it has such a keep to name. Plain kept bytes of at most 0.1 GB are never
news; uncommitted or unpushed work, a stash, ignored files that are no known build output, a
stopped rebase, merge or bisect, and commits no branch or remote protects are news whatever
their size. A tree kept
because a live agent holds it, or only because its dead-tree dwell has not passed yet, is
never in it. A broken sweep configuration, a failed repo clean or cache prune is one
BLOCKED tell per episode, and so is a uv cache that another process holds: it is not pruned,
the tell names the holders (pid, agent when known, since when) and the next sweep tries again.
An unreadable path inside a tree instead raises one ask naming
the path, its owner uid when proven and the repo retire hook that can make it removable.
"Freed" leaves out a file that a hard link outside the removed directory still holds (a package
cache's), and the word `unshared` after a size says it was counted that way. A tree that is still
there after its removal is named, with nothing counted for it.

A retired agent's tree takes its `HEAD` reflog with it. Commits only that reflog (or
`refs/worktree`) holds are first written to `bundles/<date>-<agent>.bundle` in the host's data
dir: `git fetch <file> 'refs/kept/*:refs/restored/*'` in the repository brings them back. The
bundle leaves out what the remote's default branch has, so it opens where that history is. Where
it cannot be written or checked, the tree stays. Uncommitted work, submodules and repositories
inside the tree keep it as before. Nothing removes a bundle; `doctor` says their number and size.

A worktree with no owner (no agent in it, no spawn record, no mark) is not left for you to find.
The host asks the agent its name points to to claim it (`agent-fleet worktree claim <path>`),
then that agent's lead to look inside, and lists what neither answered for on one card, among the
questions that are not urgent: keep or give up each. A tree all of whose files the default branch
has is on no card: the cleanup takes it after 3 days, and the sweep's report says what holds it if
something does. On the card stands which files the default branch lacks. One from [before the fleet](#what-was-there-before-the-fleet) is not on it: it has a
card of its own. `agent-fleet doctor` names them all as `ownerless`. The warm trees of
`scripts/merge-gate.sh` beside a checkout are asked about by nobody, and neither is a tree you
locked with `git worktree lock`: the lock is the answer "keep". `doctor` says "locked" of it.
A tree an agent claimed on another host (`agent-fleet claim-tree`) is not removed at once: that
host's cleanup takes it after 3 idle days when it is clean and pushed, or when the default branch
has its changed files.

A tree a killed gate left, with tracked files deleted and its build output showing as untracked,
can be given up like a clean one ([what that takes](PROTOCOL.md)). A gate script's temporary
checkout `merge-gate.XXXXXX` that nothing used for an hour is removed by the next
`agent-fleet merge` of that repository; `git worktree lock` keeps one,
`AGENT_FLEET_KEEP_GATE_TREES=1` in the merging host's environment keeps all.

An agent that ran `git worktree add` itself does not strand those trees: a linked worktree of
a connected repo is attributed to an agent when a pane process ran in it or its directory or
branch names exactly that one agent. The fleet marker is written only when the tree provably
dates from while the agent was up — a tree it merely entered or one made before it came up
is nobody's. The agent's retire then takes them under the same guards; a kept one's commits
and uncommitted work leave as patches under `retired-patches` first, and the kept line
names them. With a new or changed env file or key among the uncommitted work, no patch of that work is
made: the kept line names the file.

With `[retire] transcripts = "delete"` (default `"keep"`) a retire also takes a claude agent's
Claude Code leftovers: the folder under `projects` of the profile's `CLAUDE_CONFIG_DIR` (the
default `~/.claude` when the profile never sets it) named for the worktree path — every
non-alphanumeric character a dash — and the same-named dir under the scratch root. Exact name only, and only when
no live path still encodes to it, so a checkout's own folder is never taken. In the machine's
`fleet.toml` the switch also lets a due sweep take the dead folders left under its agent-tree
roots; each reports the count and bytes freed.

### What the fleet cleans up by itself

`setup` says this in short before it starts anything. All of it:

- What was on the computer before the fleet stays until the person says yes: worktrees, by when they
  were made, and running programs, by when they started. After 3 days one card asks, once, about the
  old worktrees nobody used; programs are left alone. What was in a project before it was connected
  counts the same, with a card of its own for each project connected later. The rules below are for
  what comes later. A fleet from before there was this rule does not know what was there before it:
  there the 3 days hold for every worktree, and `agent-fleet doctor` says "no record of when the
  fleet started here".
- Old worktrees (extra folders of the project, made with `git worktree`). One can be deleted after
  3 days without a commit or a checkout in it, if everything in it is committed and pushed, or is on
  the remote's default branch already, and no program runs in it. A temporary one that is on no branch: after 6 hours. The whole folder goes,
  with the files git ignores, such as `.env`. The branch stays. To keep one:
  `git -C <its folder> worktree lock .`
- The worktree of an agent that has ended: after 6 hours. Changes that are not committed are saved
  as a patch first; the files git ignores are not. With commits that are not pushed it stays, and so it
  does with a new or changed env file or key that git does not ignore. So do not keep your own work
  there.
- The fleet's own copies of a git index, `agent-fleet-index-*` in the temporary folder, which a host
  that was stopped in the middle of a look left there: when a host starts, those over an hour old.
- Programs left running in the background, such as a preview server whose terminal was closed, in a
  worktree that no agent uses: one in herdr's worktree folder, also one you made there, or one the
  fleet made for an agent that has ended. They can be stopped after 10 minutes, in an ended agent's
  worktree sooner. In your own worktrees elsewhere and in the project's main folder they are left
  alone. To keep one: run it in a terminal window that stays open, not in the background.
- When the disk is nearly full: build caches, which fill again by themselves.

[Clean up worktrees](#clean-up-worktrees) has every condition, and
[what was there before the fleet](#what-was-there-before-the-fleet) how its age is told.

### Where saved changes are

When the fleet retires an agent or removes the worktree of one that has ended, it saves
uncommitted changes there as a patch first: one file that holds the changes, new files too, but not
the files git ignores. A file that was staged one way and changed again has its staged version in a
second patch, `...-staged.patch`. Only you can read these files. Before the worktree goes, the patch
is read back and compared with what is on disk.

The worktree stays, and the agent's lead is told why by file names alone, when:

- something in it fits in no patch: work inside a submodule, a repository of its own, a merge
  conflict, or a file that was staged though git ignores it,
- the patch cannot be written, or does not give the same files back,
- an agent is retired, nobody decided yet, there are unsaved changes, and it also has an env file, a key or a note (`*.md`)
  that git ignores and that is not as in the main checkout, or a new or changed env file or key,
  also one that git tracks (a deleted one does not count). `agent-fleet retire <agent> --decide=stash` then takes the worktree: an ignored file goes
  with it, and a new or changed secret is in the patch,
- its agent had ended already, and there is a new or changed env file or key that git does not ignore.
  What git ignores keeps nothing then. The lead is told once; to end it, commit or undo the file, or
  `agent-fleet retire --worktree <folder> --decide=stash` takes the worktree with the secret in the
  patch. The agent's lead gone too, its successor is told, or the coordinator.

A worktree with no unsaved changes goes with its ignored files. The answer of a retire, and the report
of the cleanup for an ended agent's worktree, name up to 20 of them that are not as in the main checkout: env files and keys, notes, then pictures and recordings.
It keeps no copy of them.

Nothing removes these files: they stay until you delete them. They lie in the folder
`retired-patches`:

- on Linux in `~/.local/share/agent-fleet/`,
- on a Mac in `~/Library/Application Support/agent-fleet/`,
- for a fleet with a name in `instances/<name>/` below that,
- or where `retire_patches` in the machine's `fleet.toml` says.

A file is named after the branch and the time, and its first line names the worktree it came from.
To put the changes back, in a checkout of that branch:

```sh
git apply <the file>.patch
```

### What the fleet did

The Stats tab of the board covers the last 7 days (UTC); a switch at its top makes them 30 days or
all. A number the log holds only for a part of them says since when. It begins with up to six boxes: the time
saved (an estimate, see below), the questions agents settled without you, the disk space freed, the
tasks finished, your decisions on the product, and the goals. The numbers are those of `stats
--did`; what has not happened has no box. The sign in a box's corner says how it is counted.
A press on a box goes to its list at the end of the page.
Before the first task the page says since when it counts, and on the first day it has no squares.

Below, each thing is a square, day by day, in one of four views: the changes that went in, the questions to you, the tokens (a square is 100,000) and the disk
space cleared (a square is 1 GB, by project only). The first three split by team or by project; a
team is named after the agent that leads it, and what the log does not say is "not recorded". A
change is named by its title, else by the task its author held, else by its number. A question's
text is there only while the Inbox lists it. The squares and tiles show 30 days at most, and a line
says so under "All". The view of the tokens also names the tasks that wrote the most in the days
chosen, under "All" of all days, with a list price where every token of a task has one. Under the squares, three tiles count the changes sent
back before the merge, each task's time to its first change, and the share of tokens from a cheaper
model.

Last, what was done by name: goals, your decisions with your answers, tasks finished, changes
merged, agents' folders cleaned up, and the questions one agent settled for another. Each list
shows its newest three; a press opens the rest. "Asked you" stands on a task that had a card for
you. Tasks that ended with a report and no change are listed again with the report itself:
some are missed, none is made up, and a task that names a pull request is left out. "Why it was
sent back" opens the messages that sent a change back, whole, with their senders. A question, an
answer or a report is cut to one line of 300 characters, without a path or web address at its
start. The page stores none of these rows in the browser.

<img width="828" alt="The board's Stats tab in the dark theme, with invented figures of 7 days: six boxes (time saved, attention saved, space freed, work done, your decisions, goals), and under them the changes as a square each, day by day, coloured by team" src="images/stats.png">

`agent-fleet stats --did` prints, for the last 7 days, the last 30 and all time: PRs merged; of the
reviewed ones, those sent back with `CHANGES`; the time from the first `READY` to the merge; and
the questions you answered and those taken back before an answer, each on the day it closed, and
how many are open now; the questions to each lead; and the hours agents with a task stood still, waiting for you, CI, a lead or nobody the log
names. A lead with none of those reasons is waiting for its team's work and has a row of its own. One that is done and whose PR is merged or closed, or that said `DONE`, waits for nobody. An hour counts once, in that order, and an agent released at `READY` holds no seat, so that wait is not in them. It counts only what the log records and says from which day.
A question told to a lead has no id of its own, so the number says where it went, not who answered.

Then what the fleet did for you, for the same periods (#2725): tasks finished, and how many of them
never had a card for you; questions one agent asked and another settled; merged changes that were
sent back before the merge, each once; commands that hung and were ended; handovers to a fresh
session; agents closed and their folders cleaned up; goals reached; and your decisions on product
choices, with the answers whose rule is none of the listed names beside them. "Apart from those
tasks" leaves out what an agent did that held one of the tasks finished without a card, so that
adding the rows counts nothing twice. A task opened again is not finished, and `setup`'s own test
is in none of these.

Last comes the time this saved you: two minutes for each task finished without a card, for each
other question settled and for each other change sent back, and one for each other hung command,
rounded down. It is an estimate, set low, and not measured: "other" leaves out all that an agent did
that held one of those tasks, so for a lead that lives long it counts too little. It counts from 27 December 2026, as
older logs do not hold all of it, and says so beside the number where the period begins earlier.

### What the tokens went to

`agent-fleet stats --tokens` prints the tokens the hosts counted (#1721): per task, per lead with
its team, and per day and model. It takes the last 14 days, or `--since`; the state keeps the
newest 90 days that hold something. Output and all input stand apart and are never added;
`--parts` shows input as new input, cache write and cache read, and `--json` gives everything, all
tasks included. A lead's row holds the rows of the leads under it. A reviewer's task has its own
row. A `*` marks a partial total, and the lines under the tables say why. Claude Code and Codex are the
programs counted so far.

Beside the counts stands an estimate in dollars at list price, once a host says what a price needs;
until then there is no price column. It is not a bill: a subscription does not pay by token. The
rates, with the page and the day each was read, are in
[`src/prices.toml`](../src/prices.toml); nothing is fetched. `at least $X` says that some tokens
have no price (a model with no row, counted before prices were, not at list price), and the lines
under the tables say which; `price unknown` stands where none has one. A machine replaces a row in
its own fleet.toml, in USD per million tokens:

```toml
[prices."claude-opus-5-6"]
input = 4.0
cache_write = 5.0        # the shorter cache lifetime
cache_write_long = 8.0
cache_read = 0.2
output = 20.0
```

A binary from before this table refuses a fleet.toml that has it: remove it before you roll a
machine back.

The board shows the same counts, once there are any: on each task, its output and all input over
the 90 days kept; under a lead's row on the Agents tab, the lead and its team over the last 7
days; and on the Stats tab the view **Tokens**, over the last 7 days. `unknown` stands where nothing
could be counted, never 0.

Once anything has a price, the board shows it in the same three places, with a line that says it is
not a bill (under the tasks also the day of the list prices); the tokens not at list price are said in the task's
details. A change of `[prices]` takes a restart of the hub.

### What the cleanups freed

Closing an agent removes its scratch folder, but not a repository in it that could be somebody's
work: one whose remote is an address or a path outside the temp dirs, or a worktree whose
repository cannot be read. It is looked for in every folder, build output and packages too, and a
folder the host cannot look into counts as work. The scratch folder is then moved to `.held` beside
the sessions' folders, and each such repository is removed only when the host proves
it holds nothing unique: every commit on the connected checkout's remote or on a branch or tag
of that checkout, nothing uncommitted or
stashed, no hook or setting of its own, every ignored file equal to the checkout's. A repository
with no file in it, in its index or in any commit, holds nothing, whatever its remote. What stays is
told to the agent's lead once, with the failing proof, and listed by `doctor`. No agent is asked to
delete it: push or copy what is needed, and the host, which looks again at each disk pass, removes
what is no longer unique.
Nothing mounted in a scratch folder is removed: unmount it, then delete the folder.
The sweep and a retire remove a copy by the same proof: an ignored file equal to the checkout's
does not keep it, a differing one does and is named. A repository with no remote, or one in a
temp dir, is taken for a test's and goes with the folder.

A running agent that is done with build output in its own scratch folder hands it over with
`agent-fleet hand-over <folder>`, run in its pane: the host removes it when it proves all of
it (`agent-fleet hand-over --help` names the proofs), else the folder stays and the answer says
why.

When an agent is retired, its pane closes or its spawn fails, its scratch folder goes, but one
with such a `keep`, or with something in it that cannot be read, stays whole, and the host's log
says where.

A closed agent's scratch folder that the host's sweep may remove (`[sweep]
remove_leftover_scratch`, off by default) stays at any age with a file named `keep`, also empty,
in its root or in the root of a `scratchpad` in it; one with files of its own goes 30 days after
its last write.

`agent-fleet stats --disk` prints the total, the days and the averages in a terminal, for the last 7
days, the last 30 and all time, in UTC days (#1995). The Stats tab shows the last 7 days, by project.

Only measured sizes are counted (#2102): the disk blocks that came free. A Mac's sizes cannot be
measured honestly yet, since a clone shares blocks, and most cleanups from before the fleet
measured this way were not measured exactly.

A cleanup is one record in the fleet's log that freed something: the answer to a retire, or the
notice of one disk sweep on one machine. "Per cleanup" is the exact space by its cleanups; "per day" is
the exact space by the days from the first exact cleanup, or the period's start, to today, empty
days too. A file that a hard link
outside the removed directory still holds is not counted. A sweep that freed under 0.1 GB and had
nothing to tell sends no notice, so it is not counted either.

**Not recorded** is what the log does not say, and nothing is guessed. After a retire's answer or
a sweep's notice the host writes `disk.freed` records: the bytes by kind, and the repository of a
removed linked worktree. So "Not recorded" holds:

- by repository, what no record and no retire's path gives one: for a sweep, all but the linked
  worktrees it removed;
- by kind, what a sweep removed with no record of its kind, such as what a repository's own
  `clean` command or `docker prune` freed, and the sweeps from before these records;
- by machine, nothing: every cleanup has its host.

The line under the card says how much has no record of kinds.

## Per-worktree dev environments

A repository with an `.agent-fleet/dev.toml` gets a dev environment per worktree: each worktree
has a slot with its own ports and values, its own services, and the shared infra.

```sh
agent-fleet dev up --api --web   # infra, then the services; waits for health, prints URLs
agent-fleet dev status           # starting/running/failed/stopped, healthy, env changed
agent-fleet dev logs api
agent-fleet dev down             # this worktree's services only; --release frees the slot
agent-fleet dev db reset         # the repo's [db] command; refuses a database another worktree uses
agent-fleet dev test unit -x     # the repo's [test.unit] with this worktree's env
agent-fleet dev agents           # the fleet's agents here: worktree, slot, PR and its health
agent-fleet dev prs              # your open PRs everywhere, their health and the agent on each
```

The file format, the commands and how slots are shared are in [docs/DEV.md](DEV.md).

## Run the hub and host as services

**A Homebrew install** (#1834) has no clone and builds nothing: `brew upgrade agent-fleet` is its
update. It changes no file of Homebrew's, `self-update` answers with that command, and `doctor`
names a Homebrew host whose build differs from the others'. After the upgrade a running hub and
host go on to the new version by themselves, in the same process; a sealed host exits for its
supervisor instead. Only a higher version (or the same commit) is followed: after a downgrade,
restart them by hand. In a service file name `$(brew --prefix)/opt/agent-fleet/bin/agent-fleet`,
never a `Cellar` path. While `brew` swaps its link, for about a second, the `agent-fleet` command
is not there: one run just then fails, and can be run again.

Run one release on every machine. **Which first:** the hub's machine. A host older than the hub
skips the events it cannot read, and they stay in the log; a hub older than a host refuses them,
and they are not in the log. The host's log says which. One `brew upgrade agent-fleet` moves a
machine's hub and host together.

`self-update` (and the host's own check every 5 minutes for a newer, binary-affecting
`origin/main`) rebuilds the binary, and then the host **exits with status 75** so that its
supervisor starts the new binary.
Before it exits, the new program reads the host's log beside it (`agent-fleet host --check`, at most
15 minutes) and saves what it read, so that the restart itself is short. The host works on
meanwhile. The host's log says how long each start took; `doctor` names a last one of a minute or
more, and why.
A macOS host takes only a commit that CI published a build of, so no Mac runs code that no Mac
has tested: it follows a merge later than a Linux host (CI publishes about one build in five
merges on a busy day, typically more than an hour after the merge, so wait for that too between the
two steps of a wire change). Pulling `main` in the clone past that commit does not hold it back.
`doctor` names it after 2 hours with no
build to take. In a fork whose CI publishes no builds, a Mac does not update.
A Linux host of `main` takes only a commit whose Linux checks passed. When none ahead has, it
stays where it is; to build the head anyway, copy the running program aside first (this keeps no
`.prev`), then run `cargo install --locked --path .` in the clone and restart the service.

A host that follows `main` updates by itself at most once an hour, or once in 5 minutes where its
last start was silent for under 5 seconds, then to the newest commit it may take. It waits for its
merges (at most 3 hours) and for tells due to ring and not rung yet (at most 3 minutes)
([details](PROTOCOL.md#self-update)). So a merge can be on it up to an hour later, or later still
while merges run. To have it at once: `agent-fleet self-update`.

A machine can follow releases instead of `main`, with this in its own `fleet.toml`:

```toml
[update]
follow = "releases"   # default: "main"
```

It then takes the newest release after the commit it runs, a merge alone changes nothing on it, and
it never goes back to an older one. It downloads the release's program instead of building it, when
`gh` can check who made it ([details](PROTOCOL.md#self-update)). Remove the table before
rolling the machine back to a binary from before this setting: that one refuses the file.

**A release is broken.** At once, with no build: rename `agent-fleet.prev` over `agent-fleet` (both
are beside each other where it is installed) and restart the service. That alone does not stay: a
`self-update` still waiting, or the next check, may build the newer program over it. So go on at
once: to go back to an earlier release and stay there, add the release, the full commit its tag
names and the time to the machine's `fleet.toml`:

```toml
[update]
hold = { release = "0.1.5", commit = "<40 hex characters>", since = "2026-12-27T10:00:00Z" }
```

The host looks within 5 minutes, then takes that release (0.1.6 and later as its ready program; an older one is built, which takes as long as a build does),
and takes nothing newer until you remove the
line ([details](PROTOCOL.md#self-update)). `doctor` there says the machine is held, and for how
long.
A host started by hand stays down after an update.
(A host whose data dir is in a temp directory is a test run that updates and sweeps nothing:
[scratch hosts](PROTOCOL.md#scratch-hosts).) The hub follows a replaced binary by itself
(same pid), so it needs a supervisor only to start at login and to recover from a crash. The new hub
binds its addresses before it refolds the log, so a request made during the refold waits for it
instead of being refused; only the instant of the restart itself is not covered.

An update that is due goes before the next merge gate: the gates that run end, the next
`agent-fleet merge` waits at its gate until the host has updated (at most 30 min, then it starts
whether or not it has).

To hold updates on one machine (say a release must not reach it until a fix is merged), hold
the update lock of the clone its binary was built from. One update runs per clone, under an
`flock` on `agent-fleet-update.lock` in the clone's git dir. While another process holds it,
the 5-minute check asks for nothing, and a `self-update` there waits and then answers "another
update is running", keeping the binary it runs:

```sh
systemd-run --user --unit=af-update-hold \
  flock "$(git -C <clone> rev-parse --absolute-git-dir)/agent-fleet-update.lock" sleep infinity
systemctl --user stop af-update-hold   # release: the next check updates
```

On macOS, run the same `flock … sleep infinity` in a session that stays open (`flock` comes
from Homebrew's `flock` formula), and end it to release.

### Before you go back to an older version

An older program does not know what a newer one let you write. `agent-fleet prepare-downgrade`
says for every key which versions refuse it. Before you go back to 0.1.10 or older:

- Run `agent-fleet rules --undo --all` if you ever ran `rules --take`
  ([your own rules](#your-own-rules-and-the-programs)).
- Make every repository's `fleet.toml` that [leaves lines out](#a-repositorys-own-settings) whole
  again. 0.1.10 takes nothing from the machine's file for such a repository: without its `brief`
  line it refuses the file, without profiles and rules of its own it has nothing to start an agent
  with.
- Take these out of the machine's `fleet.toml` and every repository's, if you wrote them: `[merge]
  mode` (also under `[merge.repos]`), `[review] also`, `readers` and `one_more_for`, `[tells]
  quiet_to_leads`, `[coordinator] force_lead_handover`, `[classes]`, `[roles]`, `[decide]`.
  0.1.10 refuses a file that has any of them.

0.1.11 and 0.1.12 know all of these. They refuse `[widen]` and `[profiles.<name>.widen]`, as every
older version does: take those out before you go back to 0.1.12 or older. Going back to 0.1.12
only, take out just those, by hand: `prepare-downgrade --apply` also takes out what 0.1.12 reads.

If one stays in the machine's file, no agent starts: `spawn` refuses, and its error names the
setting. With `[merge] mode` no merge goes through either. With `[tells] quiet_to_leads` or
`[coordinator] force_lead_handover` the older host does not even start, and its hub runs on
defaults, without phones.

Once the older version is installed, and before you start its coordinator: the newer program
renewed `coordinator.md` in the settings folder, if you never edited it. The new text has the
coordinator start agents with `--estimate`, which 0.1.10 does not know, so it refuses those
starts. If the file contains `--estimate`, move it aside and let the older version write its own:

```sh
mv coordinator.md coordinator.md.newer   # in the settings folder
agent-fleet init                         # writes only the files that are missing
```

If you edited the file and put that passage in yourself, take only the passage out. `brief.md` can
stay.

When a release tightens task-ownership attempts, upgrade the writers first and the hub last:
a new writer's `re` is accepted by an old hub, while an old writer that omits it is refused by a
new hub even for a task it already owns. The hub refolds the log on startup and keeps pre-attempt
writes in the order they were originally accepted; their assignment and terminal event ids then
become the attempts new writers name.
A refusal for a missing `re` says the writer predates task attempts; a spooled `task done` from
such a writer lands in `spool.rejected.jsonl` and is lost, so update every writer before the hub.

**A new fleet on Linux** can have these made for it: `agent-fleet setup --service` asks for your yes
(without a terminal: `--agreed services`), writes units for the hub, the host and, with tmux, its
server, with the `PATH` of your login shell, and turns lingering on, so that all your services start
with the computer. A unit that stops after five faults in five minutes stays down, and `setup
--check` names it. `setup --remove` takes away the units it wrote and you did not change. herdr's
server is not a service yet, and an agent that herdr brings back after a restart runs without the
fleet's settings. On a fleet that `setup` started
in panes, `setup --service` moves the hub and the host into services and `setup --no-service` moves
them back; no agent is ended or started again (neither runs while the coordinator is on its way
between a pane and a chat, and while such a service move is not finished `coordinator move --to
t3code` is refused; `--to herdr` never is), and what they say is then in `journalctl --user -u
<unit>`. Before you go back to an older version of the program, run `setup --no-service`: an older
`setup` does not know this move, and its `--remove` leaves the services running. Where `systemd-oomd` runs, it can still
end a whole service at once. All of them, and so every agent, end when your user's service manager
(`user@<uid>.service`) ends, and systemd does not start that one again by itself: a new sign-in, a
restart of the computer or `sudo systemctl start user@<uid>.service` does. With tmux only its unit
starts the server: the host waits for it, a spawn asked meanwhile waits too and is refused, with the
command, while the unit is down. A start while another server answers on the fleet's socket is
skipped, and the host starts the unit once that server is gone: to have it stay off, `systemctl
--user disable` it, as `stop` on a unit that does not run leaves no trace.

**By hand, systemd `--user`.** `Restart=on-failure` restarts on any non-zero exit, 75 included.
Put both files in `~/.config/systemd/user/`. `%h` is your home directory; take the socket and
session from `herdr session list`.

The files here and the launchd file below name `agent-fleet` as `cargo` installs it. For another
install, put what `command -v agent-fleet` prints in its place, and its folder first in `PATH`. With
Homebrew that is the link in `$(brew --prefix)/bin` (or `$(brew --prefix)/opt/agent-fleet/bin`),
never the versioned `Cellar` folder behind it, which an upgrade removes.

```ini
# agent-fleet-hub.service
[Unit]
Description=agent-fleet hub

[Service]
ExecStart=%h/.cargo/bin/agent-fleet hub
Environment=PATH=%h/.cargo/bin:/usr/local/bin:/usr/bin:/bin
Restart=on-failure
RestartSec=2

[Install]
WantedBy=default.target
```

```ini
# agent-fleet-host.service
[Unit]
Description=agent-fleet host
After=agent-fleet-hub.service

[Service]
ExecStart=%h/.cargo/bin/agent-fleet host --herdr-socket %h/.config/herdr/herdr.sock --session default
Restart=on-failure
RestartSec=2
# With tmux the host starts the tmux server: without this, a stop or restart of the unit ends
# that server and every agent in it.
KillMode=process

[Install]
WantedBy=default.target
```

```sh
systemctl --user daemon-reload
systemctl --user enable --now agent-fleet-hub agent-fleet-host
loginctl enable-linger "$USER"         # keep them running when you are logged out
```

**Sealed host token (Linux, #547).** The host runs as the agents' user, so a token file it can read,
its agents can read, and an agent could post as the host. To close that, run the host from a *system*
unit started by root. First mint the host its own token (`agent-fleet mint-token host:<name> --out
<file>` on the hub machine; the shared token or an `agent:` token protects nothing, since every agent
reads it, and the agents' own `token` file stays where it is). Then, as root:
`sudo <full path of agent-fleet, as command -v agent-fleet prints it; sudo's secure_path drops the folders of cargo and Homebrew> --hub <hub address> --token-file <file> host-install --user <user> -- --herdr-socket
<socket> --session <session>` (arguments after `--` are `agent-fleet host`'s; the source file must be a
regular file owned by that user, not a symlink). It copies the token to a root-owned 0600 file, copies this binary to a
root-owned path the unit runs as root (so nothing the agents can write ever runs as root), pins the
hub address in the unit (the host never reads it from a data directory its agents can write), and
writes `/etc/systemd/system/agent-fleet-host.service`. At each start the launcher puts the token in a new session
keyring as a possessor-only key, drops to your user and starts your `agent-fleet host`; the host takes
the key once, revokes it and turns non-dumpable, so a same-uid process can neither read the key nor the
host's memory. The `coordinator tick` the host starts gets no token either: it hands what it writes
to the host, which posts only what a tick writes. Then stop and disable the host's user unit, delete the host token file you passed (only
that one), and `systemctl daemon-reload && systemctl enable --now agent-fleet-host`. To pick up a new
launcher, run `host-install` again. Install it only after every host runs a binary that has
`host-install`. Limit: the host binary the launcher starts is the user's, which self-update
rewrites; a process that replaces it gets the key at the next start (see PROTOCOL.md). macOS has no
equivalent: the host reads its 0600 file and the risk stays.

**macOS, launchd.** `KeepAlive` with `SuccessfulExit = false` restarts on a non-zero exit, 75
included. launchd does not expand `~` and its `PATH` is short, so give full paths and the `PATH`
that holds `cargo`, `git` and `gh`. Save as `~/Library/LaunchAgents/agent-fleet.host.plist`
(replace `/Users/you`, and take the socket and session from `herdr session list`), then `launchctl load ~/Library/LaunchAgents/agent-fleet.host.plist`. A hub
plist is the same with `hub` as the only argument and its own `Label`, and it needs the same
`PATH`: the hub runs `gh` to read a PR's head, and without it every verdict is refused (#634).
The hub warns at start when it cannot run `gh`.

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>agent-fleet.host</string>
  <key>ProgramArguments</key>
  <array>
    <string>/Users/you/.cargo/bin/agent-fleet</string>
    <string>host</string>
    <string>--herdr-socket</string>
    <string>/Users/you/.config/herdr/herdr.sock</string>
    <string>--session</string>
    <string>default</string>
  </array>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key>
    <string>/Users/you/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>
  </dict>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>
    <false/>
  </dict>
  <key>StandardErrorPath</key>
  <string>/tmp/agent-fleet-host.log</string>
</dict>
</plist>
```

**No supervisor.** A shell loop restarts the host after an update and stops on any other exit:

```sh
while :; do agent-fleet host --herdr-socket <socket> --session <name>; [ $? = 75 ] || break; done
```

### The hub's and the host's own log file

Off by default. With this in the machine's `fleet.toml`, each daemon writes what it prints to
`log/hub.log` or `log/host.log` in its data directory (readable by you alone), and still shows it
where it did before, without the time the file puts in front of a line:

```toml
[log]
file = true
max_mb = 10    # a part is renamed to `.1` at this size; one old part is kept
keep_days = 7  # a part is renamed at this age, and `.1` removed this long after its last line
```

Restart the daemon after a change. Add `[log]` only after every machine runs a binary that knows
it, and remove it before you roll a machine back: an older binary refuses a `fleet.toml` with a
table it does not know.

- A terminal that stops reading holds up only the copy to it. It catches up from the file, and
  says how much it missed when the file has moved on twice.
- While the disk is full the lines reach neither the file nor the terminal. The terminal says so,
  and the file says how many lines were lost once it takes them again. A panic's lines and a
  child's are not counted.
- The size is looked at every 100 ms, so a writer without pause can take a part past `max_mb`
  before it is renamed: 583 MB was measured with one writing about 2.5 GB a second.
- A removed or emptied log file is noticed: the daemon opens it anew, or reads it from the
  start.
- So a line can stay up to twice `keep_days`.
- While the file is on, what a daemon prints to stdout comes out on its old stderr, not on its
  old stdout.

## Your windows come first

Agents' builds and tests run below your own programs, so that a busy fleet does not freeze the
machine you sit at. It covers the agent programs the host starts (and so everything they run),
`agent-fleet run --heavy`, the merge gate and a new tree's `ready` script. Your terminal, the multiplexer, the hub and the host
stay as they are. Nothing is limited or stopped: a job that has the machine to itself is hardly
slower.

- macOS: the QoS clamp `utility` (`taskpolicy -c utility`). The host replaces the pane's shell by
  itself under it before the setup lines, so the shell reads its startup files twice. A shell
  that may not run under it stays as it is.
- Linux: niceness 10, and the last best-effort disk priority (`ionice -c 2 -n 7`).

The host asks a pane's shell which class it is in. One that does not say it is lowered is named in
the host's log, and its agent starts all the same.

**On Linux this orders only what shares a control group.** The kernel divides the CPU between
groups first, whatever their niceness: of two busy loops held on one CPU for 10 s, in one group
the one 10 steps lower got 1 s and the other 9; in two groups each got 5 s. Agent programs are in
the group their multiplexer server was started in (with `[limits]` on, their commands move to
`af.slice`). Where your own programs are in another group, as a second login session or a user
service is, the lower niceness does not put them ahead.

A hub, host or multiplexer server that an agent's command starts is in the lower class for good,
since a program cannot raise its own priority back. Start such a server from your own shell, or as
a service.

It is on by default. To switch it off, put this in the machine's `fleet.toml` and restart the
host (remove it before a rollback: an older binary refuses the file):

```toml
[priority]
lower = false
```

It does not cover an agent that was already running, until it is spawned or restarted; a session
the fleet did not start; T3 Code, whose panes have no shell; or a container an agent starts.

A lower class does not free memory. While a job of the heavy queue (`[heavy]`) runs, the host
also watches the machine: when for a minute the 1-minute load stays over 3 a core while memory is
short (the same floor the queue admits by), or over 8 a core whatever the memory, it tells the
job's owner `HIGH LOAD`, with what it measured and the job's processes, once per job; where the job
is nobody's or the coordinator's own, the coordinator. It stops nothing. macOS and Linux alike.

When several jobs wait for the heavy queue, a merge check goes first, then whatever has waited 30
minutes, then reviewers, then the order of your goals and tasks, then age. Right after a merge
check the job that has waited longest has a turn, if it asked before every merge check that waits:
checks back to back starve no older job, and a younger one does not go first. While a merge check
runs, the next one has no precedence. The same order picks
among queued spawns and offers of work. `agent-fleet priority` prints it; `agent-fleet goal before`
and `agent-fleet task before` change it, for the coordinator or you, and so do the arrows of **In
order** on the board's Goals tab, for you
([PROTOCOL](PROTOCOL.md#the-one-order)).

## A machine that gets short

The host looks at its machine every 30 seconds, on macOS and Linux, with no setting, also while no
agent and no heavy job runs. It tells the coordinator before the limit is reached; while no
coordinator is up it tells the leads on that machine too.

| | It rings when | It is over when, for an hour (disk: three) |
|---|---|---|
| Memory with swap | the system itself says so for 5 minutes (macOS: its pressure level is a warning and a second sign is there; Linux: programs waited for memory over 10% of the last minute); or swap is over 30% of the memory with under 25% free, for 10 minutes; or under 20% is free and the last half hour leads to 5% within 20 minutes | over 15% is free, the swap is under 22% or 30% is free, and the system says nothing |
| Memory, critical | for a minute: macOS says critical, or under 10% is free | |
| Disk | under 5 GB is free, or under 15 GB and the last half hour leads to 5 GB within 20 minutes; both only when the host's own sweep did not help within 10 minutes | over 10 GB is free |
| Disk, critical | under 2 GB is free | |
| Load | over 3 a core for 15 minutes | under 2 a core |

Of more than 40 GB of memory these shares are taken as of 40 GB. On a small disk the four lines are
at most 2, 5, 10 and 15% of it. The disk is the one the worktrees are on: a home or data folder on
another disk is not watched there. One shortage is one message, one more if it becomes critical (and
again if it becomes so after six hours of not being it), and one when it is over (`MACHINE SHORT`,
`MACHINE CRITICAL`, `MACHINE OK`). It has the numbers and the five biggest programs by name, also
those that are not the fleet's, and how much of them is; a process that could be read only in part
is counted as such. For a full disk it has what fills it by kind, and what the host freed itself;
what the host kept and why is in the sweep's own `DECIDE disk floor`. The host stops nothing for it.

The message asks for no new agents and no heavy work there for an hour, not until it is over: a Mac
gives its swap back late, so an episode can stay open for days after the machine can be used again.
`agent-fleet top` on that machine prints the numbers. Work may start when over 25% of the memory
(of 40 GB at most) and over 10 GB of the disk are free and the load is under 3 a core.

What was told stands in `machine-watch.json` in the host's data folder, so a restart rings nothing
twice. `machine-watch.log` beside it has one line of numbers every 5 minutes, for two weeks at most
(250 KB): time, free memory, swap, load, free disk, macOS' level, Linux' percent. It is there to check
these limits, goes nowhere else, and may be deleted. A scratch host does not watch.

## On battery

With `[heavy]` set, no job of the heavy queue starts while the machine runs on its battery under
30%. A job that waits says so, and starts once the machine is on AC or charged to 30%. Jobs that
run are not stopped, and an agent coming back after a crash does not wait: what it then builds
waits in the queue. A desktop, a machine on AC and one whose power cannot be read never wait; a
mouse's or a phone's battery is not the machine's.

The host of any machine with a battery also tells the coordinator once at 20%, once at 10%, and
after those once when AC is back. This happens without `[heavy]` too. A tell right after the
machine slept on battery says so, so that alarms after a wake are not taken for something else.
The hosts listing and the board show a host's charge while it is on battery.

Change the level, or set 0 to turn the waiting off, in the machine's `fleet.toml` (remove the
line before a rollback: an older binary refuses the file):

```toml
[heavy]
min_battery_percent = 30
```

It covers your own `run --heavy` jobs too, not only the agents'. A build or a simulator an agent
starts outside the queue is not held.

## When memory runs out

On Linux, a spawned agent is the first the kernel ends when the machine runs out of memory, so
that the hub, the host, the multiplexer and your own programs are not. The host gives the agent's
pane an `oom_score_adj` of 500 before the program starts, and everything the program starts
inherits it. A Claude Code agent's commands get 800 (through `CLAUDE_ENV_FILE`, unless you set
that yourself), so its program outlives a command of its own that runs away. It needs no root and
no service manager.

This limits nothing: it only says who goes first; the limits below do. It does not cover:

- an agent that was already running, until it is spawned again;
- a session the fleet did not spawn: one you started yourself, or the coordinator;
- the commands of the other programs, which rank as their program does;
- a multiplexer, hub or host that an agent's command starts itself: it inherits that command's
  number;
- containers an agent starts, which the container daemon runs;
- macOS, which has no such number.

### Limits

Switched off by default. The machine's `fleet.toml` switches them on and sets them:

```toml
[limits]
on = ["s-12", "gate"]          # agents by name or profile, and the merge gate; true: all
command_memory_gb = 16         # not set: 16, at most 60% of the machine's memory
command_tasks = 6000           # processes and threads
agent_memory_gb = 24           # not set: 24, at most 75%
agent_swap_gb = 2
agent_tasks = 8192
all_agents_memory_percent = 85
```

With the switch on for an agent, the file Claude Code sources before each command moves the
command's shell into a scope of its own, inside a slice of that agent, inside one slice of all
agents. A command past its cap is ended whole by the kernel and reads as exit status 137. A command
past its tasks starts no new ones. The agent's program is not moved: it lives on, and so does it
when the service manager restarts, which ends the commands then running. A change takes effect at
an agent's next command, about two seconds after the change; no agent is restarted. The exception
is an agent that was up when this build of the host arrived: Claude Code read the old text at its
first command and pastes it before every one since, so neither switching on nor off reaches it
until it is started again or told `/clear`. `doctor` names an agent the switch covers whose group
no command has been in. The merge gate, named `gate`, gets the limits of one agent; a gate the
kernel ended for memory answers `did not finish: memory limit`, which is not a failed gate, and the
merge may be run again. A detached job (`run --detach`) ended for memory is told where a blocker
waits on its pid: `pid N is gone: the group of the command that started it was ended for memory`,
with the caps. The host knows it from the user journal; where that cannot be read, the word is only
that the pid is gone.

Whatever goes wrong in the move (no `busctl`, no service manager, a manager that does not answer),
the command runs, with no limit; after two failures in a row an agent's commands do not try for a
minute, and the host logs why. With no user service manager (a container), with the older layout of
control groups (v1 or hybrid), and on macOS, there is no limit: `setup --check` and `doctor` say
so. `setup` itself warns only where `[limits]` is switched on and cannot work, or cannot be read. A
manager older than systemd 253 takes no `OOMPolicy` on a scope: the command then asks the kernel
itself to end it whole (`memory.oom.group`).

A command ended for memory shows only `Killed` and exit 137, so `hook unread` tells the agent at
its next tool call: a limit ended it, run it smaller or in parts. It names the agent's own limit
when the kernel says that one ran out. A background command gets no hook of its own when it ends:
its word comes with the next tool call. The tasks limit ends no command: a fork in it fails.

What is not covered:

- commands of programs other than Claude Code, and the agent's program itself;
- a server an agent starts by hand (a plain `tmux`, `herdr server`, a web server of its own): it
  is in that command's scope, under its cap, and ends with it. The fleet's own are moved out: a
  hub, a host, and a herdr or tmux server `agent-fleet` starts. A scratch hub or host
  (`agent-fleet dev up`, a data dir in `/tmp`) stays inside;
- containers an agent starts, which the container daemon runs;
- what a command leaves running (`setsid`, `&`) stays in its scope and ends when the service
  manager restarts;
- CPU: a command that only spins is not limited.

## Cursor agents

The fleet starts Cursor's CLI, the executable `cursor-agent`, not the Cursor desktop app. On each
machine that is to run one:

1. Install Cursor's CLI, so that `cursor-agent` is on `PATH`.
2. Sign in there once, yourself: `cursor-agent login`. The fleet never signs in and reads no key.
3. `herdr integration install cursor`.
4. Add the `cursor` profile to `fleet.toml` if `init` did not (see `docs/fleet.example.toml`).

Cursor renamed its CLI to Grok Build, whose updater replaces `cursor-agent` with itself. Where
`cursor-agent --version` answers `grok …`, a `cursor` spawn and `coordinator cursor` refuse, and
`init` writes no `cursor` profile: use [Grok Build](#grok-build-agents).

Then spawn with `agent-fleet spawn owner/repo#123 --profile cursor`, with `--host <name>` for
another machine. A spawn on a machine that is signed out fails and says so, without typing
anything into the pane: any key there starts a login.

Not there yet: a tmux host cannot start one, no usage limit is reported for it, so nothing hands
it off when its account runs out, and a tell reaches it at the turn boundary. The fleet's guard,
which refuses a raw `kill` or an agent started outside herdr, has not been seen to run inside
Cursor, and the profile's `--force` lets such an agent run any command: know that before the first
spawn.

## Grok Build agents

Three steps on the machine that is to run them:

1. Install Grok Build (`curl -fsSL https://x.ai/cli/install.sh | bash`) and sign in once, yourself:
   `grok login`. The fleet never signs in and reads no key.
2. `agent-fleet init` writes the `grok` profile. Where `fleet.toml` exists already, it prints the
   block to paste.
3. Start an agent as with any program: the board's start field, the coordinator, or
   `agent-fleet spawn owner/repo#123 --profile grok`.

The fleet does the rest. Each agent gets a `HOME` of its own, its guard hook in its tree and Grok's
kernel sandbox. Where herdr's integration for grok is missing, the fleet installs it into your
`GROK_HOME` (`~/.grok`). A spawn says before it starts when Grok is not installed, is another
program of that name, or is signed out. A used-up account cannot be asked beforehand: the agent
starts, meets the limit and shows as blocked on quota, with its lead told.

The profile may pick the model, the reasoning effort and `--permission-mode`. `init` writes
`auto`: Grok's own review reads each command that needs one and stops what looks dangerous to
it. `default`, also used when the profile names no mode, asks before most commands. A profile
pasted without the line stays in `default`: add `args = ["--permission-mode", "auto"]`. The
fleet's guard and sandbox hold in both, and the fleet always allows `agent-fleet` commands, so a
tell or `task done` waits for nobody.

Know before the first spawn:

- Grok does not ask before every command: in `default` mode `touch` runs unasked. What bounds an
  agent is the sandbox and the guard hook, not the prompt.
- `git push -u` pushes, but cannot record the upstream: the sandbox keeps `.git/config`.
- A usage limit is seen only once Grok shows it, at the start or later: `ps` shows QUOTA and the
  lead is told. The screen names no reset, so no `on_quota` handoff runs on a guess, and the fleet
  reads the screen again after 30 minutes. `Try Again` there is yours to press.
- It needs herdr for its state; a tmux host does not read its screen.
- Each Grok agent leaves a line for its tree in your `trusted_folders.toml` (in `GROK_HOME`, else
  `~/.grok`): Grok writes it when a start trusts the tree, and the fleet does not take it out.
- Web search passes the guard, opening a page does not: the guard is asked before each and refuses
  Grok's page tool. Grok's own transcript of the session keeps the words searched. What x.ai itself
  opens for a search the guard does not see. Whether x.ai searches inside an answer without asking,
  for a signed-in account, is not known.
- To take the search tool away, set `GROK_BACKEND_SEARCH = "0"` in the profile's `env` in
  `fleet.toml`: Grok's own models are then not offered it. Whether that also stops a search inside
  an answer is not known. Where Grok's settings name a search model with an endpoint of its own,
  the tool stays, and the guard is asked there.
- The guard was proven on Grok Build 2.0.25, on Linux, in both modes with a stand-in model
  (`scripts/grok-live-proof.sh`), not yet with a real account's model. On another major version
  `doctor` says so.

## Wire the agents

For Claude Code, add this to the project's `.claude/settings.json` (Devin CLI reads the same
file) or to `~/.claude/settings.json`:

```json
{
  "hooks": {
    "PreToolUse": [ { "matcher": "Bash|exec", "hooks": [ { "type": "command",
      "command": "command -v agent-fleet >/dev/null 2>&1 || exit 0; agent-fleet hook bash" } ] } ],
    "PostToolUse":      [ { "hooks": [ { "type": "command", "command": "agent-fleet hook mail || true" } ] },
                          { "hooks": [ { "type": "command", "command": "agent-fleet hook unread || true" } ] } ],
    "PostToolUseFailure": [ { "hooks": [ { "type": "command", "command": "agent-fleet hook unread || true" } ] } ],
    "Stop":             [ { "hooks": [ { "type": "command", "command": "agent-fleet hook signal || true" } ] } ],
    "StopFailure":      [ { "hooks": [ { "type": "command", "command": "agent-fleet hook signal || true" } ] } ],
    "Notification":     [ { "hooks": [ { "type": "command", "command": "agent-fleet hook signal || true" } ] } ],
    "PreCompact":       [ { "hooks": [ { "type": "command", "command": "agent-fleet hook signal || true" } ] } ],
    "SessionStart":     [ { "hooks": [ { "type": "command", "command": "agent-fleet hook signal || true" } ] } ],
    "UserPromptSubmit": [ { "hooks": [ { "type": "command", "command": "agent-fleet hook signal || true" } ] } ]
  },
  "statusLine": { "type": "command", "command": "agent-fleet hook statusline" }
}
```

If you wire the hooks in both files, keep each command byte-identical: Claude Code runs an
identical command once, but a differently spelled one (a full path) twice, and two `hook unread`s
show each tell twice.

These lines are for a claude that you start. One that the fleet starts has its hooks from the fleet,
a worker, a lead and the coordinator, also in its T3 Code chat, but no other agent in T3 Code. Its `hook bash`
names agent-fleet by its full path and, where that is gone, takes the one on the PATH. With neither
there, or when the guard ends badly or takes over 20 seconds, the command is refused with words that
say why. So:

- Such a claude is not started, restarted or handed a task while agent-fleet is at neither place.
- While you update agent-fleet, a command waits up to 5 seconds for it. `self-update` does not take
  a build whose guard fails on a harmless command.
- When it stays away, the host tells the agent's lead once, or you by a card, and `doctor` says it as
  `guard`. Install agent-fleet again. An agent whose path changed gets the new one with
  `agent-fleet restart <agent>`.

- `hook bash` refuses a raw `kill`, `pkill` or `killall` (use `agent-fleet kill`, which will not
  kill another agent's work), an agent started outside herdr (use `agent-fleet spawn`), a
  `herdr pane send-text|send-keys|run` or `herdr agent prompt|send-keys` into another agent's
  pane (use `agent-fleet tell`), and — in a pane a running agent holds (a person's own shell
  passes) whose working directory, or the checkout a `cd`/`pushd`/`git -C` in the
  command aims at, is a repository's own checkout — a command that moves its HEAD:
  `git checkout <ref>` and its switching forms, `git switch`, `gh pr checkout`,
  `git reset <ref>` or `git rebase` (use a worktree or `gh pr diff`; restores and recoveries
  pass, and so does a target the hook cannot resolve — see `docs/PROTOCOL.md`).
- `hook bash` refuses a command that ends a whole multiplexer server with every agent on it:
  `tmux kill-server` and `kill-session`, `herdr server stop`, `herdr session stop` and
  `herdr update`. An agent's own throwaway server stays free, as
  `tmux -S "$TMPDIR/s" kill-server`; what you type in your own shell is not touched.
- An agent that keeps asking for permissions (3 prompts in 15 min, or one waiting 15 min) is
  told to its lead once, and shows in `ps` and `doctor`. Questions it puts to you are not counted.
  Nothing is changed: its level stays as its profile set it.
- A `claude` the fleet widens to no questions (no fleet does yet) is refused more, with the
  allowed form named. Refused: deleting outside its own worktree and `$TMPDIR`, or either of them
  whole, or the worktree's `.git`; a push by force, one that deletes, or one to the default
  branch; `git reset` or `git clean` in another repository; `gh pr merge`, `gh repo archive`,
  whatever `gh` deletes and `gh api` that writes; a `find` that would delete the worktree's `.git`
  with the rest; removing another worktree, `git branch -D`,
  `git stash drop` and `clear`; `rsync --delete` where any plain word after the first lies outside,
  since it may be the destination (write an option's value as `--option=value`); and whatever the guard cannot read in such a place. A shell line
  of `Monitor` is judged too, and a hook that cannot run refuses the call.
  **What it does not see:** sending and paying (a mail, a message, a paid or foreign service is an
  ordinary command to it); what a script, a `make`, `npm` or `just` target or a build deletes or
  pushes; `python -c`, `node -e` and other languages; git and shell aliases, functions, a command
  name from a variable, text piped to `sh`, a here-document fed to a shell or a `$(…)` inside
  one; a command behind a runner it does not know (`parallel rm`, `flock`, `su -c`,
  `coproc`, `ionice`, `busybox`, `docker exec c rm -rf /x`); what another tool deletes in its own place (`docker volume rm`,
  `kubectl delete`, `aws s3 rm`, `terraform destroy`, `psql -c "drop table x"`); `>` over a file,
  `Write` and `Edit`, `mv`, `truncate`, `dd`, `git rm`, `git checkout` and `git restore`;
  `git stash pop` (the stash is shared, so it can take another agent's), `git branch -M` and `-f`,
  `git update-ref -d`, `git gc --prune`, `git reflog expire`, `rsync --remove-source-files`;
  other `gh` writes (`secret set`, `workflow run`, `release create`, `repo edit`,
  `pr close --delete-branch`); another forge client, `curl`, the web or an MCP tool; a `cd` that
  fails, may not run (`[ -d x ] && cd sub; …`, `cd sub & …`, `cd sub | …`) or happens in a loop, a
  function or a sourced file: what follows is judged as if it had run once, where it stands. A hook that runs past its time limit passes,
  and the agent can edit the settings file that names it. It guards against a slip, not against an
  agent that wants round it. A comment that itself spells a refused command is refused too.
- An Antigravity profile with `--mode auto` needs a terminal sandbox. Where the host has none,
  the agent runs and asks at each command: its lead is told why, and `doctor` names the host
  until a later start has one. The fleet changes no system setting.
- Antigravity gets `hook bash` from the fleet: a spawn writes a plugin of the fleet's,
  `.agents/plugins/agent-fleet/`, into the agent's worktree and keeps that folder out of git. It
  asks about `run_command` and the keys sent to a running command, and whatever keeps it from
  answering is a refusal. Any other tool whose name holds `command`, `terminal`, `shell` or `exec`
  is refused too (`command_status` excepted), so an MCP tool such as `execute_sql` is. A
  repository's own `.agents/hooks.json` is left alone. An `agy` is not started where something
  else is in that folder, or where `~/.gemini/config/config.json` switches the plugin
  `agent-fleet` off or cannot be read (`agy plugin enable agent-fleet`), or where the
  repository's `.agents/plugins.json` excludes it. Nor is an `agy` older than 1.6.5, the oldest
  seen to load such a plugin, or one whose `--version` cannot be read (`agy update`). An agent in
  place, in a checkout of its own, gets no such folder; one that is started there with
  `--dangerously-skip-permissions` runs with no question and no guard, so its lead is told once and
  `doctor` names it with its host: use a worktree, or a lower level. Holes: agy lets a call pass
  when its hook takes over 30 s (#2941); the agent can edit the files (#2948); the plugin switched
  off while agy runs stays off unseen; and the version asked is of the host's `agy`, not of one a
  profile's own PATH finds.
  An `agy` whose profile starts it with `--dangerously-skip-permissions` is also refused what a
  widened `claude` is (above), judged by its own worktree and scratch folder. Each start writes the
  hook of its own level anew, and one that cannot be written keeps `agy` from starting. The same
  holes hold there, and with no question asked they weigh more: a hook over its 30 s lets the call
  pass (#2941), the agent can edit the plugin (#2948), and `agy`'s own tools that write or delete
  files are not asked about.
- Codex gets `hook bash` from the fleet at each spawn, in a worktree and in place, on its command
  line and for that run only: nothing is written into the checkout or into `~/.codex`. The
  fleet confirms exactly this one hook in your place, and no other: a hook of anybody else still
  waits for your review, and the ones you trusted run beside it. While one waits, a spawn stops at
  codex's question about it: review it once in codex, or remove it. The guard sees what codex runs in
  its shell tool, not its other tools. The host asks codex
  before each start whether it runs the guard, and starts it only on a yes. Codex says no when its
  config, or the repository's, switches hooks off. An agent also needs a codex that knows
  `--no-daemon`, 0.156 or newer: an older one may work in a server in the background that has no
  guard, so it is refused (`codex update`; one before 0.126 has no such command, install it anew).
  A codex agent that runs while you update the fleet goes on, and meets this at its next start. A
  restart asks again before it closes anything. The codex that is asked is the one that starts, with
  the `CODEX_HOME` and `HOME` of the agent's own shell: if a
  start-up file of the host's shell makes `codex` an alias, a function or another program, the
  spawn is refused and says which of them it is, never what an alias or a function holds. In the
  `args` of a codex profile use `-c key=value` in place of `--profile`, which cannot be asked about. On
  [T3 Code](#run-on-t3-code) the fleet hands codex no arguments, so it runs without the guard there.
- `hook mail` hands a busy agent that takes no typed input (Devin CLI) the tells that arrived
  while it worked, at its next tool call.
  The same `hooks` block works in Devin's user config, `~/.config/devin/config.json`, for every
  repository at once. `doctor`, run on that host, names each directory a devin works in whose
  settings and user configs lack the `PostToolUse` `hook mail`: a devin there hears a tell only
  when its turn ends.
- `hook unread` hands a Claude Code agent its unread tells at its next tool call, whatever the
  turn is doing, so a tell sent during a long turn is not left waiting for the turn to end. It
  marks one read only when the session's transcript shows its text: a tell the harness dropped
  (it moved the call to the background) or cut is shown again, at most 3 times in all, and then
  marked read with a line in the host's log. With no transcript to read, a tell is marked read as
  it is printed. Silent with none, with the hub down, outside
  herdr, for subagents and for any other program. The host's typed doorbell still reaches the
  agent at the turn boundary; `agent-fleet read` then finds nothing. Devin CLI gets its tells by
  `hook mail`; Codex and Antigravity (`agy`) have no tool-call hook that adds context for the
  agent, so theirs arrive as before.
- `hook signal` reports rate limits, permission prompts, questions and turn ends as
  `agent.signal`, so `ps` and `doctor` can say why an agent is stuck. On `Stop` it also keeps a
  coordinator's or a lead's turn going, once, when its last message asks a question and the turn
  raised or named no open ask of its own (see `docs/PROTOCOL.md`). And on `Stop` it marks read
  the tell that started a Claude Code turn, so one answered in words is not rung again.
- Devin CLI's compactions are counted only when they complete: add
  `"PostCompaction": [ { "hooks": [ { "type": "command", "command": "agent-fleet hook signal || true" } ] } ]`
  to the `hooks` of `~/.config/devin/config.json`. Without it a Devin agent is never handed off
  for a worn-out context; `doctor`, run on that host, says so.
- `hook statusline` records Claude's rate limits for the host to publish as the agent's quota.
  To keep your own status line, wrap it: `agent-fleet hook statusline -- <your command>`.
- A spawned claude and the coordinator do not read your user settings, so the fleet gives them
  their status line: your `statusLine` command from `~/.claude/settings.json` (or
  `$CLAUDE_CONFIG_DIR/settings.json`) run by `/bin/sh`. It runs every 60 s and after each message; your `refreshInterval` is not
  carried.
  Without one, or when it fails or takes over 5 s, they show context used and the 5 hour and
  week limits with their reset times. It is read when the agent starts; for one already running,
  `agent-fleet restart` reads it again.
- A Claude Code the fleet starts, the coordinator too, draws in the
  [classic renderer](https://code.claude.com/docs/en/fullscreen) (`tui` in the fleet's own
  settings file), so that the multiplexer keeps its text and Panes can read it back. The price, in
  those panes only: you give up what the fullscreen renderer adds, such as mouse clicks, an input
  box that stays at the bottom, and its flat memory in long conversations. A fullscreen choice
  you saved (`/tui fullscreen`) reaches the agents too: their History then shows one screen. To keep
  yours and have the agents alone classic, set `env = { CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN = "1" }`
  in their profile in `fleet.toml`. The coordinator has no profile: for it, put `"tui": "default"` in
  `.claude/settings.local.json` of the folder it starts in. A Claude Code below 2.1.110 gets no
  setting. An agent that runs keeps what it has until its next fresh start.
- Claude Code may offer its fullscreen renderer when it starts. The fleet never answers: the spawn
  fails and says so. Answer it once in a `claude` of your own.

Tell the fleet who coordinates. A hub has one coordinator, over every connected repository.
`agent-fleet init` writes the generic coordinator agent (`agents/coordinator.md` in this repository)
as `coordinator.md` in the config dir. To change it for the machine, write your rules into
[`rules.md`](#your-own-rules-and-the-programs) beside it; it follows the text in the prompt.
The rule that a question to the operator is a card is added to the coordinator prompt and to a
spawned lead's brief when the file behind it does not state it.
`agent-fleet coordinator` prints it followed by a "Connected repositories" section: for each
repository, the project rules to read first (`.agent-fleet/coordinator.md`
and `AGENTS.md`, whichever exist; a repository with none is listed as
having none). Project rules extend the generic agent and never replace it. Start the coordinator
with that prompt:

```sh
agent-fleet coordinator claude              # in this terminal
agent-fleet coordinator codex               # Codex, in this terminal
agent-fleet coordinator omp                 # Oh My Pi, in this terminal
agent-fleet coordinator cursor              # Cursor, in this terminal
agent-fleet coordinator claude --pane <id>  # in a herdr pane at a shell prompt
```

Its first message has it run `agent-fleet role me root-coordinator`. A host's scoped token may not
declare a root: the hub refuses it with a 403, so run that command once with the shared token (or
spawn with `--level root-coordinator` from the root). With no connected repository it still starts
and tells you to `agent-fleet repo add`. OMP receives the prompt as text via
`--append-system-prompt` and uses its own model settings. The prompt is visible in the process
arguments, so keep secrets out of it. `cursor-agent` has no flag for a system prompt, so it gets the
same text as its first message, under its own model and permission settings. Codex is told in its
first message to read the prompt's file, `coordinator-prompt.md` in the config folder. Only Claude
and Codex support `--pane`, and only Claude `coordinator rotate`.

**Codex needs full access for it.** Trust of the folder and what codex may do stay your own codex
settings here. The coordinator runs `agent-fleet` commands that reach herdr and the hub. With codex's
default rights (no `sandbox_mode` set: read-only) it started and did not get the role. Full access is
what it says: that codex asks you about nothing, and the fleet's guard is what is left.

Give it to the coordinator alone, by a profile of its own in `fleet.toml`:

```toml
[profiles.codex-coordinator]
kind = "codex"
prefix = "cc-"
args = ["--sandbox", "danger-full-access", "--ask-for-approval", "never"]
```

Then spawn it: `agent-fleet spawn owner/repo --title coordinator --name coordinator --level
root-coordinator --profile codex-coordinator`.

`agent-fleet coordinator codex` takes its rights from codex's own `config.toml`. It had the role with
this there, which opens every codex you start, not only the coordinator:

```toml
sandbox_mode = "danger-full-access"
approval_policy = "never"
```

Without the rights its first message has it stop and tell you so.

**Which program may be it.** Every program the fleet knows, by `agent-fleet spawn … --level
root-coordinator` and by a handoff of the role. A coordinator works in your own folder, and the
fleet's guard (see [Wire the agents](#wire-the-agents)) reaches only `claude` and `codex` there.
Grok Build never works in your folder: with `--branch <name>` it works in a worktree of its own, and
there it has the guard. Any other starts with one warning: nothing checks whether a command of its
ends processes that are not its own or starts agents outside the fleet. For Devin that holds unless
you added its hook yourself. On T3 Code, where the fleet gives a program no arguments, that goes for
`claude` and `codex` too. A lead without the guard gets the same warning. It is in the output of
`spawn` and `handoff`; of a handoff the host makes itself the agent's lead is told, or the
coordinator. A codex that should have the guard and would not run it is refused, as in every spawn.

`agent-fleet coordinator <program>` is narrower: it starts `claude` and `codex`, `omp` and `cursor`
with that warning, and refuses the others until the guard reaches them. Codex is asked about the
guard before, as in every spawn, and what was asked is what starts: in this terminal by its full
path, with `--pane` by the pane's own shell and with its settings. To choose the profile and its
model, spawn it: `--level root-coordinator --profile <name>`.

Its session is named `coordinator` (claude's `--name`), so `/resume` and the Claude app list it
by that name.

One coordinator serves every repository, so it need not stand in one checkout. `[coordinator] cwd`
in the machine's `fleet.toml` names its folder, the one above the checkouts say:

```toml
[coordinator]
cwd = "/path/to/repos"   # absolute
```

`coordinator <program>` and `coordinator rotate` both use it;
unset, the program starts where the shell stands. With `--pane` and in a rotation the pane's shell
is moved there first, and the program starts only when the OS says the shell stands there. A folder
that is missing or no folder, one claude does not trust (run `claude` there once and accept) and a
pane whose shell cannot be read are refused before anything starts; a rotation refuses before the
old session is told to exit. A coordinator resumed by hand (`claude --resume`) keeps neither the
folder nor the lean start: `doctor`, on its host, shows a `coordinator` finding, and restarts
nothing. If the `cd` still fails after the old session left, the rotation
starts the new one in the old folder, says so in its prompt and sends one `BLOCKED`.

In a folder above the checkouts the coordinator loads no repository's `CLAUDE.md`, settings or
permission allow-list by itself (its prompt names each repository's rules to read), `ps` shows no
repository for it, and Claude keeps transcripts and its auto memory by folder: the old folder's
stay where they are. Move the memory over by hand if you want it.

A binary from before this key refuses a `fleet.toml` that has it. Set it only once every
`agent-fleet` on the machine (CLI, hub, host) knows it, and remove it before a rollback.

To have the hub run it for you, spawn it: `agent-fleet spawn owner/repo --title coordinator
--name coordinator --level root-coordinator`. A root-coordinator spawn gets this prompt as its
brief in place of `brief.md`, and the level declares its role. Its claude session is named
`coordinator` as well, unless the profile's `args` already name it. This repository also ships the
agent for other harnesses as `.agents/coordinator.md` and `.claude/agents/coordinator.md`, both
links to `agents/coordinator.md`.

`agent-fleet tell coordinator …` then reaches it, and the host tells it about hung and orphaned
processes.

The idle check belongs outside the model, and `agent-fleet host` runs it: every 5 minutes it starts
`agent-fleet coordinator tick` as a program of its own, which is killed after 4 minutes, never two
at once. The machine whose coordinator holds the role does it, and with no coordinator up the hub's
machine. **A cron job or LaunchAgent for it is no longer needed and may go.** One that stays on the
same machine does no harm: both take one lock, and the host leaves its own tick out when one
completed lately. One on another machine is not seen: it does not repeat a `CHECKS`, `CHANGES` or
red-branch tell, and a line of a `TICK` that another machine told in the last two intervals is not
told again.

A tick asks GitHub, for each connected repository, 3 GraphQL requests and 3 to 9 REST requests
(measured; more while CI runs, and the first tick of a machine reads each CI job once), and for the look at running
jobs 2 REST requests and one for each unfinished run. So that
it stays at a tenth of the hourly limit, the host ticks every 5 minutes up to 8 repositories,
every 10 up to 16, every 15 up to 24, and so on.

To switch the host's tick off, in the machine's `fleet.toml`:

```toml
[vars]
host_tick = "off"
```

It is in `[vars]` because an older `agent-fleet` refuses a file with a key it does not know
elsewhere. `doctor` says so when the word is neither `on` nor `off`.

A machine's first tick takes what it sees as the baseline, so a new fleet is not told every open
PR: only those that fail a check or conflict, and a repository or probe that could not be read.

The tick snapshots
host pressure and quota exhaustion from fleet state, the watched open PRs of every connected
repository (`[watch_prs]`, above), and the shell probes configured in `[coordinator_tick.probes]` in the machine's
`fleet.toml`. Only a diff sends the coordinator a `TICK` tell; an unchanged snapshot ends in
one line and no model turn. An agent that ended its turn waiting on CI gets one `CHECKS` tell
when its PR's checks at that head end, green or red, unless it already sent READY there.
A repository with a `[merge] gate` whose default branch is red (a job of a workflow that also runs on PRs failed in a
push run and has not passed on a newer commit; a job GitHub cancelled or refused before it ran does not count; a branch that requires no status check is
never called red) is told to the root and its leads at once, and `agent-fleet merge` takes only the PR
whose body has `Fixes-main: <failed sha>` until each failed job has passed there, or a whole run is green.
A job whose machine GitHub lost, or never gave it, does not count either, on GitHub's own annotation of that job.
The coordinator's tick starts such a job of the newest run again, once; lost a second time it is said as never
tested. A run with another failed job stays red and is left alone.
Such a machine is noticed while the job still counts as running, for every watched open PR and every default branch: a
step more than 2 minutes past its own `timeout-minutes` has nobody left to end it. The tick then tells the PR's agent
and its lead, or for a default branch the root and the leads, once for each attempt. In a repository with a `[merge]
gate` it also starts that job again, once for each job and commit: on the default branch, and for a PR an agent of the
fleet holds, never a person's. GitHub starts no job of a run that still goes on, so the tick ends the run first, and
only when no other job of it works or waits. Everywhere else, and when it is lost a second time, the tell has the
commands to do it by hand. For a step without a `timeout-minutes` that the workflow file says plainly this cannot be
known, so give each step one.

In such a step a job is told as slow instead, to the same agents, once it runs twice as long as usual and at least 5
minutes more. Usual is the middle of its last 20 green runs on the default branch; with fewer than 10 nothing is said.
It may be a test that hangs or a machine that is gone: the fleet ends and starts nothing. A job told at three commits
that each ended green is left alone for a week.

When jobs wait for a machine 20 minutes longer than usual, the lead for CI (else the repository's lead) gets one tell
for all of them, with how many wait and how long, and one when it is over. For a machine of your own that takes no job
it says that it may be off.

When every failed job ran on a Mac, the PRs behind it do not wait for one: once a PR with that `Fixes-main` line has
merged and Linux is green with it, merges go on while the Mac proves it. A job that fails again with the mend in holds
them until it passes, however many mends follow.
A run started by hand lifts the red too, once every failed job has passed in it and none of its jobs has failed or been
cancelled; it has to start after the red run and on its commit or a newer one.
Another PR still merges past a red workflow whose `paths` filters, of `push` and of `pull_request`,
match none of its files (and touches no file that workflow is made of under `.github/`): the merge says which, and for a
PR it holds, why.
A red whose workflow file was removed by a commit after the failed one, with no workflow of that name left, holds
nothing any more: the merge says by which commit.
A scheduled run that fails there is told to the same agents and holds nothing.
A notice whose workflow was removed or disabled by hand is taken back, once; one that GitHub disabled for inactivity
is said, with the command that enables it. Neither moves the hold on merges.
A host, quota, PR or failed-lookup entry must differ from the reported
baseline for half an hour before it may wake the coordinator (a probe: one tick), counting from
the first differing tick and ending only when the value has been back at the baseline for a
full dwell — what settles inside its dwell and stays never rings.
`--baseline` stores the first snapshot without waking it, and
`--dry-run` prints what would change. A probe command's trimmed output is the state being
watched, so make it deterministic and exclude timings or other noise. Its output is stored in
the machine config dir and, when it changes, quoted to the coordinator. If PR collection or a
probe fails, the last value is kept and one stable `unavailable` marker wakes the coordinator.
The host's tick replaces the coordinator's old in-session cron or loop: delete that job.

The rest of this section is for a tick you schedule yourself, with `host_tick = "off"`.

On macOS, use a LaunchAgent, not cron. A cron job cannot read the login keychain, where `gh`
keeps its token: every repository answers HTTP 401 and the tick marks all PRs `unavailable`. A
LaunchAgent runs in your login session and can read it. Save this as
`~/Library/LaunchAgents/dev.agent-fleet.coordinator-tick.plist` (Homebrew paths; the
`EnvironmentVariables` `PATH` must contain `gh`):

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>dev.agent-fleet.coordinator-tick</string>
  <key>ProgramArguments</key>
  <array>
    <string>/opt/homebrew/bin/agent-fleet</string>
    <string>coordinator</string>
    <string>tick</string>
  </array>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key><string>/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin</string>
  </dict>
  <key>StartInterval</key><integer>300</integer>
  <key>StandardOutPath</key><string>/tmp/agent-fleet-coordinator-tick.log</string>
  <key>StandardErrorPath</key><string>/tmp/agent-fleet-coordinator-tick.log</string>
</dict>
</plist>
```

Load it into your GUI session, and check that it ran:

```sh
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/dev.agent-fleet.coordinator-tick.plist
launchctl print gui/$(id -u)/dev.agent-fleet.coordinator-tick | grep -E 'state|last exit'
```

To change the plist, `launchctl bootout gui/$(id -u)/dev.agent-fleet.coordinator-tick` first,
then bootstrap it again.

On Linux, use cron (or a systemd timer). Cron starts with a short `PATH`, so use an absolute
binary path and a `PATH` that contains `gh`:

```cron
PATH=/usr/local/bin:/usr/bin:/bin
*/5 * * * * /usr/local/bin/agent-fleet coordinator tick
```

A named instance adds `--instance <name>` after `tick` (in the plist, one more `<string>` each).

`agent-fleet doctor`, run on the host where the root coordinator is up, shows a `tick` finding
when no tick ever completed there, or the last one did more than 30 minutes ago: the host is not
running, or the command fails. A `--dry-run` or a failed tick does not count, and neither does one
whose tell or `pr.state` was refused or could not be kept (a 409 is no such refusal: the fleet moved on
meanwhile). The host's log has the reason.
Without the tick, red or conflicting PRs wake nobody, no `CHECKS` is sent and `pr.state` is not
refreshed. `doctor` only reports it; `--apply` installs no scheduler.

Relayed tells to the coordinator go out as one digest per window (`[tells] digest_sec`, 300 seconds
unless set). When two or more have waited over two windows and were not rung, `doctor` shows an
`undelivered` finding with their number, since when, and the host that owes the digest. Only on the
coordinator's host does it know that host's window: elsewhere it takes the default and says so, so a
host with a longer window may be named there too early.

The coordinator runs for days and its context grows. `agent-fleet coordinator rotate` hands the
role to a fresh session in the same herdr pane under the same name. A coordinator that sits in a
chat in T3 Code is not rotated: for a fresh chat, in a terminal, `agent-fleet coordinator move
--to herdr`, and once that is done `agent-fleet coordinator move --to t3code`. When the machine's fleet.toml
sets `[coordinator] rotate_at_tokens` (default 150000), the host watches the context size the
claude statusline hook reports and tells the coordinator to rotate once it crosses the threshold.
It also tells it after 3 automatic compactions in one session, once its turn is over. The
domain-leads are asked to hand themselves over by the same two rules, one at a time; their default
is 250000. (`[coordinator] force_lead_handover` would have a host hand over a lead that does not do
it itself. It is off, and was tried on throwaway fleets only, never on a fleet at work: leave it
off until a release says otherwise.) A value set
in the machine's fleet.toml counts for both, and a repository's own
`.agent-fleet/fleet.toml` may set the key for its leads, which then wins over the machine's. A
file that holds only that key adds to the machine's; a binary from before refuses it, so add it
once every host runs one that knows it. Implementers are never asked by size. `agent-fleet
doctor` says when a threshold lies above what an agent ever held before it compacted. A
coordinator that does not rotate, or whose rotation failed and left it in place, is told again
after its next compaction or 6 h; the fresh session a rotation starts counts anew. The coordinator first writes
a handover (open asks, in-flight work, decisions pending, standing leads) to
`coordinator-handover.md` in the config dir; rotate refuses one that is missing, empty or over 30
minutes old, any caller that does not hold the role, a holder whose reported kind is not `claude`
(an omp or unidentified coordinator is never replaced with Claude), and a coordinator with no
herdr name (`agent-fleet adopt <pane> coordinator` names it). Then the coordinator ends its turn. Once
it is idle it gets `/exit`, and a new session starts in the pane with the coordinator prompt plus
the handover. If claude answers `/exit` with its "Background work is running" dialog (a scheduled
task or a background job is alive; its footer's case varies by claude version), rotate picks
option 1, exit and stop tasks: the tick probe runs outside the session, so there is no in-session
schedule to rebuild. An old session still in the pane an hour after `/exit` with no dialog up is
reported at once (a `BLOCKED` tell to the standing leads; the rotation is still in flight, so no
`rotate.failed`), and the swap waits up to 24 h more: when that session leaves, the new one
starts, as rotate exists to make sure a coordinator runs.

If the old coordinator went to Claude Code's background (`←` on an empty prompt, `/background`),
rotate ends that session before it starts the new one. It starts none while that session is in a
turn, while a shell it started is younger than 10 minutes or still writing, or while another
background session writes under the coordinator's name, and says so at once:
look with `claude agents`, end it or let it finish, and rotate again.

Where a rotation or a move ends with the old session not proved ended, the fleet notes it, and no
coordinator is started while it may still run: not by `setup`, by `coordinator claude`, by
`coordinator move --to t3code`, by the comeback after a restart or by a spawn of the root. The
refusal names what runs and the command that ends it; once that is done, the next start goes
through. A note that stays wrong, such as one a newer Claude Code can no longer answer for, is
taken off by a person in their own terminal with `agent-fleet coordinator forget`; an agent is
refused it. `doctor` shows the note while it stands.
The host also notes the session while the coordinator sits, so one you send to the background
yourself (`←`, `/background`) is noted too, at the latest 15 s after its conversation began. Where the records of such a note cannot
be read, as after an update of Claude Code, it stops no start, and `doctor` says so.

`[coordinator] model` in the machine's
fleet.toml is the model every Claude coordinator starts on (`--model`, by hand or by a rotation);
unset, claude's own default, which the operator's settings may point elsewhere. The root and a rotation start claude lean (#1162: no user MCP server, skill, plugin or CLAUDE.md);
three optional keys in `[coordinator]` give some back, for those two starts only, never a spawned
agent: `mcp = ["server-a"]` keeps those user-scope MCP servers of the claude config by exact name
(an unknown name is an error naming it); `connectors = true` leaves `--strict-mcp-config` off, so
the claude.ai account connectors and the built-in servers stay (claude has no flag to keep only
those, so with it claude's other MCP configuration loads too); `rules = "root-rules.md"` appends
that file of the config dir to the root's prompt (a missing file is an error). Keys absent: the
lean start unchanged.
The role and the
unread tells belong to the name, so both carry over; the swap's progress goes to
`coordinator-rotate.log` in the config dir. `coordinator-rotation.json` beside it is the rotation
state machine: a second rotate is refused while its `Rotating` attempt's pinned finish process
lives (a pid whose start is unpinned or unreadable is trusted only inside the rotation's
bounded waits), and any reader that proves the process gone fails the attempt instead of leaving
rotation off forever. The replacement never starts before the file records that the old session
is gone, so an agent herdr already sees in the pane is the replacement even before its fleet
`agent.up` folds. If the pane cannot be read and the fresh coordinator does not prove itself,
recovery waits at most 10 minutes from the last recorded swap step. A fresh session of the
coordinator on another host never completes or
resets this machine's file. While a rotation
runs, the handover is `coordinator-handover.md.rotating`; once the
swap is done it becomes `coordinator-handover.md.used`. When the swap fails (the session never
rests or never leaves, or the new one does not start after three tries), the handover goes back
to `coordinator-handover.md` unless a fresher handover was written there meanwhile, a session-
and attempt-tagged `rotate.failed` event records why (a
`doctor` `rotate` finding until a new session of the coordinator comes up), and `BLOCKED` tells
say why, with the tail of the pane's screen when the old session did
not leave; a dialog still up then gets `esc`, so the pane takes prompts again. While the old
session stays, the tell goes to `coordinator`. Once the pane is at its shell, the standing leads
are told now and the `coordinator` copy waits for the next holder of the role.

A failed rotation that left no coordinator repairs itself: the host looks every minute, and as soon
as nothing stands in the way it starts a new one with the handover, in a new workspace named
`coordinator`. It types nothing into the old pane. Until then you have a card that says why and
since when. The card also comes 5 minutes after a coordinator went in another way, also by your own
`/exit`; if that was on purpose, nothing need be done. It goes away by itself. To start one
yourself: `agent-fleet coordinator claude` in a new terminal; it is refused while the host is
starting one.
A failure before the attempt enters the rotation file has no attempt for `rotate.failed`; it is
still reported as a `BLOCKED` tell rather than only in the log.
A start try that fails (herdr can answer `timeout` while claude is still starting) counts as
started once herdr sees an agent in the pane. The first try waits up to five minutes for the
pane's shell to be back in its foreground: herdr starts no agent while the old claude still runs
its exit hooks there. A try that answers `agent_pane_busy` ends the tries:
rotate waits up to two minutes for herdr to see the agent there, and if it does not, the tell says
to look at the pane and gives no start command.
Other levels are `domain-lead`, `implementation-lead` and `implementer`, each with a `--lead`.

### The coordinator in a T3 Code chat

You can talk with the coordinator as a chat in the T3 Code desktop app while the other agents stay
in herdr. In a terminal, on the coordinator's computer, with the app open:

```bash
agent-fleet coordinator move --to t3code   # asks for a yes
agent-fleet coordinator move --to herdr    # the way back
```

`agent-fleet setup` offers the same to a new fleet on herdr, when the coordinator is Claude and
the app is open: `--agreed coordinator-in-t3code`, or `coordinator-in-herdr` for no. A person at
a terminal is asked; a program that runs setup gets the question to show them, and nothing is
started until it runs setup again with one of the two. It moves the
coordinator once, after the fleet is up; a fleet that already runs is moved by the command above
alone.

**The chat asks you before it runs a command or changes a file** (T3 Code calls this Supervised),
and waits for your answer, also while you are away. Right after the move, approve the commands of
`agent-fleet`, which stand there with the program's whole path (`/…/agent-fleet coordinator
claim …`): it is taking its place; unanswered for 30 minutes, the coordinator goes
back to herdr. Commands of `agent-fleet` that only look (`ps`, `read`, `sent`, `digest`, `leads`,
`room`, `top`, `ask ls`, `ask show`) then run without asking, each on its own; `read` marks the
chat's own tells as read. Your deny and ask rules still hold over them.
To be asked less, allow `agent-fleet` in your own Claude settings (`"permissions": {"allow":
["Bash(agent-fleet:*)"]}` in `~/.claude/settings.json`; such a rule covers commands written
`agent-fleet`, not with a whole path; the fleet does not write it. Such a rule holds for every
Claude of yours, not only this chat, and lets each start agents, which ask nothing), or pick Full
access in the chat, where it runs any command without asking. For the one launch of the chat the
fleet may act in your T3 Code; it ends that right after.

While the chat waits for you, a `tell` to the coordinator says so to its sender, and `doctor`, `ps`
and the board say it: at once while the new chat has not yet taken its place, after ten minutes
later on. If a message stays queued in the chat (T3 Code keeps it through a restart of the app),
the fleet sends nothing behind it and asks you to send or delete it.

Then pin the chat in T3 Code. The way back waits for the chat to be at rest; after it, archive the
chat, which still believes it is the coordinator. While the app is closed nobody hands
out work, and nothing starts the app after the computer restarts. The move needs the hub and every
host on the same build. **Before you go back to an older agent-fleet, move the coordinator back
first:** an older version does not see the chat and may start a second coordinator.

## Watch and steer the fleet: `agent-fleet tui`

`agent-fleet tui` opens on what waits for you and refreshes every 2 s. The top line says how much
waits for you (the number on the board's Inbox), how many goals do not move and, in red, how many
alarms only you can fix; everything else the fleet or a lead handles, and it stands under Health.
Pick a tab with its number or `←`/`→`, move with `↑`/`↓` or `j`/`k`, and read the selected row's
details below the list; where a list is longer than its room, the line under it says how many more
there are. Work and Health hold three lists each: `Tab` shows the next one. The last line has the
keys that lead somewhere from the selected row; `?` shows them all, `q` quits.

Four keys do the same on every row and in an open question: `g` goes to its goal, `p` to its
herdr pane, `t` to its task, `o` opens it on the board. `Esc` goes back, one step for each, to the
row you came from; a question you left is open again with your words in it. Where there is nothing
to go to, the screen says so. `Esc` never ends the screen. Where no browser can be opened, as over
ssh, `o` shows the address; it has no sign-in in it, so a new browser asks for one
(`agent-fleet ui`).

To answer a question: `Enter` opens it on the whole screen, `1` to `9` pick an option, `y` sends it.
Before the `y` nothing goes out, and the line says what goes to whom; any other key sends nothing.
`w` writes your own words, and an option that asks for words opens the field too. Where the board
has "Send it back", `b` does the same: the card goes to who then decides, with the words you typed
under `w`. When the hub refuses or does not answer, the screen says so and your words stay in the
field. `n` goes to the next question.

The hub holds a sent answer for its Undo time, as for the board: while "Sent." stands there, `u`
takes it back, also from the question opened again. An approval taken back approves nothing. A hub
that holds no answers sends at once and offers no `u`.

`agent-fleet tui --all` watches every instance on this machine (`agent-fleet instances`). The
lines under the title name each one with its agents, working agents and findings, `replica` when
its hub is down and its replica stands in, or `no state`; the one on screen is highlighted, and
`[` and `]` switch it. The tabs show the instance on screen, and every action and command goes to
it: its prompt starts with the instance's name. A hub that is slow or down holds up none of the
others.

![The Inbox: the questions that wait, what blocks work first, and the chosen one below](images/tui-inbox.png)

![An open question: the option picked with a number, asked back before it is sent](images/tui-question.png)

| Tab | Shows | Keys |
|---|---|---|
| 1 Inbox | What waits for you, in the board's words: the questions, "Blocks work" first, then the oldest; what a goal asks (reached? new words? a wait on you, a new goal to start); the answered questions, "Approved" for an approval; last, the newest three proposals of agents, not counted | `Enter` open a question; then `1`–`9` pick, `w` your own words, `b` send it back, `u` undo, `n` the next one, `Esc` back. On a card that marks the yes to a merge, that option's number approves: the merges and their commits are asked back, and your own words approve none. `A` is there only on a merge card that marks no yes, and approves it with your words. What a goal asks is answered on the board: `o`. `Enter` reads a proposal; it is started or turned down on the board |
| 2 Goals | By project, in the board's order: who leads it, tasks done, when it last moved; below, when it is reached, what waits, what is blocked, the lead's last words | `Enter` its questions, `t` its tasks, `p` its lead's pane, `L` give it to a lead (`goal give`; the leads who are up stand there and `Tab` completes them) |
| 3 Agents | Blocked, stuck, working, idle: state, time in it, task; from 120 columns also role, host, branch; below, what holds the chosen one up | `Enter` or `p` its pane, `m` send a message (`tell`), `R` set or clear its role, `H` hand it off (`handoff --to`) |
| 4 Tasks | The tasks that have not ended: blocked, in work, not started; time in it, owner, title; a goal's own list (`t` on Goals) has its failed tasks too | `Enter` or `p` its owner's pane, `n` new (`task add`), `a` assign, `d` done, `u` release, `x` cancel, `b` block, `B` unblock, `w` / `W` add / remove a task it waits for |
| 5 Rules | Who decides what in each project, in the board's words: who says yes to a merge, what a user sees, deploy, the test server, from 120 columns also who leads; below, what a Save waits for and the models. For reading: it is changed on the board | `Enter` all rules of the project, `p` its lead's pane, `o` its rules on the board |
| 6 Work: Worktrees | Branch, agent, unpushed commits, uncommitted files, what runs in it | `x` remove a worktree no agent or spawn holds (checked as `dev clean` checks it, again after `y`), `K` kill what a removed worktree left running (`kill`, with its own checks; a folder that is still there is left alone) |
| 6 Work: Resources | Locks the hosts report, who holds and who waits, limits, quotas | `L` add a limit, `U` remove the selected one |
| 6 Work: Flow | The pull requests that wait for a reviewer, oldest first, and why; each project's time from ready to merged | |
| 7 Health: Findings | What `doctor` found, what only you can fix first and in red, with what to do about it; what `proc` says of each process | `Enter` go to the agent, worktree or resource, `K` kill a hung or orphaned process (`kill`, with its own checks); the last line offers each only where it works |
| 7 Health: Machines | Each machine's load, memory, free disk, and whether it is over a limit | |
| 7 Health: Usage | What each agent's process tree holds, heaviest first: memory, CPU, processes, sample age; the selected row's host load, memory, swap and disk | |
| Everywhere | | `g` goal, `p` pane, `t` task, `o` on the board, `Esc` back, `:` run any CLI command (Tab completes), `S` spawn, `c` tell the coordinator, `O` the last command's output |

The number 5 is kept for the rules of the projects.

`:` runs the CLI itself, with the screen's flags, so every action writes the same events as the
CLI, with the same checks and refusals. A command that only reads (`stats`, `doctor`, `proc`,
`ui` …) runs at once; every other asks first, and `spawn` shows its dry run first. The keys fill
the command line from the selected row, for you to finish and run.

![The Goals tab: who leads each goal, how far it is and when it last moved](images/tui-goals.png)

![The Rules tab: who decides what in each project, and the chosen one below](images/tui-rules.png)

![The Agents tab: what is blocked first, then who works on what](images/tui-agents.png)

![The Worktrees tab: unpushed and uncommitted work per worktree](images/tui-worktrees.png)

![The Findings tab: what only you can fix first, then a hung process and its kill command](images/tui-findings.png)

![The help screen](images/tui-help.png)

The board has keys (#1560). `Cmd/Ctrl+K` opens a command menu that goes to a tab, an agent, a
task or a question by name, switches light and dark, and signs out. `G` then a letter opens a tab,
`C` is Start new, `/` goes to the tab's filter and `?` lists every key. `J` and `K`, or the arrows, mark the next
question, card or row, and `Enter` opens it. No key answers or approves on its own, and
while you type in a field or a terminal the keys are its own. `Ctrl+Shift+.` leaves a pane's
terminal. **Panes** has a few chords of its own, below.

The board's **Panes** tab (#1397, #1465) shows the root coordinator's and the domain leads' panes
as real terminals: give the coordinator a task there and it spreads it across the leads. The
agents are tabs above one large pane (a phone has them as a list), and the board's menu stays as
you left it, folded or not. Click the terminal to type into it.

A tab has a state mark and the name, how long ago this browser saw it change when it waits for
you, and its host when that is not the hub's machine. A row of the phone's list has its open
question, or its domain and host. Unread (bold, a blue dot) is a change since this browser last showed that
agent. The coordinator is first, then who needs you, unread done, working and the rest; they keep
their places while the pointer or focus is on them. A question that agent asked is one line under
its terminal: **Answer** opens the Inbox's own card there, with its Undo, and Escape or your
answer closes it; **Open in Inbox** goes to it.

| Keys | Does |
|---|---|
| Alt+1…9 | Agent by row |
| Alt+J | Next agent that waits for you |
| Alt+Backquote | Back to the previous agent |
| ⌘+K (Ctrl+K off a Mac) | The command menu: an agent's name and Enter open it here |
| Alt+T | Focus the terminal |
| Alt+I | Focus the composer |
| Alt+U | Read back, or jump to live |
| ⌘+F (Ctrl+F off a Mac) | Find, while reading back |
| Alt+/ | Show every key |
| Alt+D / Alt+Shift+D | Split right / down |
| Alt+[ / Alt+] | Previous / next split |
| Alt+W | Close the split |

With the focus in the terminal these chords are still the board's; every other one, `?`, `J` and
`/` included, reaches the pane.

A window at least 900 px wide shows up to three panes, side by side or stacked: the two split
chords, or their two buttons on the focused pane's row, add the next agent not on the screen. All
panes go one way; the other chord turns them. The focused pane has a border, takes the typing and
shows its question; a row or Alt+1…9 puts that agent in it, or moves to the pane that has it. Drag
a divider, or focus it and use the arrows. A split only watches: it changes no pane's size on the
machine. Narrower, the focused pane is shown alone and these chords reach the program.

**One machine under two names** (#2500), renamed with only the hub or only the host restarted
since, or a host given `--host-name`, is still the hub's own: a host that shares the hub's data
folder says there who it is, and the hub takes that name as its own only while that process runs.
Else, a host before this included, its panes are another machine's.

**A pane on another machine** (#2500) can be read, and typed into if its owner says so. A machine whose host is not
the hub's shows no terminal until its owner turns that on, per machine:

```sh
# on the hub's machine
agent-fleet mint-token panes:<that host's name> --out panes.token
# copy panes.token to the other machine, and there
agent-fleet panes on panes.token
```

The running host picks it up by itself. `agent-fleet panes off` there ends open views within a
second (a view waiting on a stalled line notices when the line moves, or after 30 s, and nothing
more is read from the pane meanwhile), and `agent-fleet doctor` on that machine says what is missing. Know what it opens:

> Once reading of a machine is on, whoever holds the hub's shared token or a paired phone sees the
> screens of its coordinator and leads, with whatever stands on them, secrets included. Every agent
> on the hub's machine could too.

The token posts nothing and reads
nothing of the hub; a lost one lets someone pose as that host's panes. Take it away by deleting its
line in `pane-tokens` beside the hub's log. Screen bytes cross your network as the hub's address
carries them: plain HTTP, so private only over a private link such as Tailscale. A host reaches
an `https` hub address with the public certificate authorities only, and these two sockets take no
proxy from the environment. Where a machine runs several hosts, one of them shows its panes.
`panes.toml` there holds what was turned on. A `remote = "type"` in it only reads: typing has a
command of its own.

**Typing** is turned on apart, on the same machine, once reading is on:

```sh
agent-fleet panes typing on     # says who can then type, and asks for a yes
agent-fleet panes typing off
```

What is typed there can run any command on that machine, as you. Whoever holds the hub's shared
token or a paired phone can then type, every agent on the hub's machine among them, and so can
whoever controls the hub's machine. Whoever holds that machine's pane token can pose as it and read
what is typed. Over plain HTTP it crosses the network readable. Text, paste, the arrow keys and the
composer's message can be typed; no file can be sent, and there is no history or *Fit to this
screen*. `panes off` ends typing with reading.

`panes on` and `panes typing on` are a person's: they refuse when an agent of the fleet runs them,
and `typing on` wants a terminal and a `yes`. That stops a mistake and an agent that follows its
rules. It does not stop one that clears its environment and leaves its process tree, or writes
`panes.toml` itself: do not count it as a guard. Turning off is open to anyone.

**The composer** is the box under the focused pane, beside the terminal: typing into the terminal
works as before. On a computer Enter sends and Shift+Enter is a new line; on a phone Enter is a new
line and the button sends. A message goes whole, as one paste and then Enter, with the paths of its
files. Each agent keeps its own draft, also over a reload, and the draft goes only once the hub says
it was typed; a refused or unconfirmed one stays with the reason and is never sent again by itself.
↑ in an empty composer brings back what you sent from here. While the agent waits at a prompt
(`blocked`), where Enter would pick what is highlighted, the composer does not send: it offers the
prompt's keys (`1` `2` `3`, the arrows, Enter, Esc) and **Send text anyway**.

**When the line is cut while you type,** keep typing: the page holds what has no answer and sends it
once the line is back, each key once and in order, also over an update of the hub. What could not go
within a minute is not typed later: the page names it under the terminal, and so it does with what
may have arrived. What you type after that is held no more until the line is back, so that no end of
a sentence goes without its beginning. Look at the pane before you type it again. Closing the tab or leaving the pane
loses what is held, and it is never stored. Hub and host must both be new enough; else a key typed
into a cut line is named at once.

**Reading back:** scroll up at the top of the live screen, press **History** or Alt+U for the last
2000 lines, with **Find** and **Jump to live**. New output is announced and the view stays; a key
that types goes back to live and into the pane. A narrow screen wraps the lines to its width. On a
phone the pane opens as **Read**, the last 200 lines brought up to date about every 2 s while the
page is in sight; **Screen** is the exact terminal, and dragging up there reads back all 2000. An
Orca pane has no read-back.

**A pane with nothing to read back.** A program that draws on the terminal's alternate screen keeps
its earlier text to itself, so the multiplexer holds only the screen and History cannot show more.
Claude Code's [fullscreen renderer](https://code.claude.com/docs/en/fullscreen) draws so; its
classic renderer does not. This holds for every pane, spawned, adopted or the coordinator's. History
says that nothing is kept above the screen where the multiplexer tells: tmux says when a program is
on the alternate screen, and History then leaves out the lines from before the program took it;
herdr says only that no row is above, which is also so for a pane that has printed no more than a
screen. Scroll such a program in its own terminal.

Which renderer a Claude Code uses follows its own rules: its environment variables, its `tui`
setting, and else its own default, which depends on your setup. For a claude it starts, the
coordinator too, the fleet names the renderer itself: the one you saved, and the classic one when
you saved none. So a saved fullscreen choice reaches the agents, and History then shows one screen.
How to have the agents alone classic is said where the guide tells what a spawned claude is given.
A claude you started yourself and then adopted keeps its own rules.

In the light theme the terminal is light: the colours programs send are rewritten for a light
background, so that text meets WCAG AA contrast. The dark theme shows them as sent.

It works on herdr and on tmux (`mux = "tmux"`). Opening the view resizes nothing and takes
nothing over. A wide pane gets a smaller font, down to 12 px; past that the view scrolls, and keeps the
cursor’s row in sight.
**Fit to this screen**, off until you press it, gives
the pane the size that reads well here: **the pane has that size in its own terminal too** until
you press `Release size`, pick another pane, leave the tab or lose the connection. It never takes
over a pane another page or client holds.

On herdr the hub reads the pane with `herdr terminal session observe`, types through herdr's
socket, and fits with `herdr terminal session control`. On tmux it talks only to the fleet's own
server (`agent-fleet-<instance>`), never your default one, and only to a pane in a window the fleet
made that still carries the agent's name. It reads with a control mode client it never writes to, types
through a paste buffer, and fits with `resize-window`. Nothing is typed while the pane is in
tmux's copy mode or its window has `synchronize-panes` on.

To start the coordinator or a lead on tmux, spawn it: `agent-fleet spawn <owner/repo> --title …
--level root-coordinator` (or `domain-lead`). `agent-fleet coordinator claude --pane` takes a
herdr pane only, and a claude you start in a tmux window by hand carries no fleet mark, so it is
not shown.

What differs from the terminal:

- Only panes on the hub's own machine. A lead on another host is listed with the reason and no
  terminal.
- An Orca pane is only its screen, read about once a second while the page is open: Orca's CLI
  has no stream. No colors, no cursor, no blank rows, no `History` and no `Fit to this screen`.
  What is typed in the agent's composer shows on its prompt line.
- No mouse.
- No live scrollback: reading back reads the last 2000 lines once, to scroll through, by wheel
  or by finger.
- The browser keeps some shortcuts, such as Ctrl+W. Ctrl+V pastes.

On a touch screen a row of keys under the terminal sends what a phone keyboard lacks: Esc,
Ctrl+C, Tab and the arrows, and `1` `2` `3` and Enter while the agent waits at a prompt. On a phone the tab opens on the list, with what needs you and its
answer buttons first; a row opens that agent on a screen of its own, and the hint beside the
buttons is left out, though a refusal and a lost connection still show.

The hub runs `herdr`, `tmux` or `orca` (`orca-ide` on Linux), so it must be on the hub's PATH
(`AGENT_FLEET_HERDR` and `AGENT_FLEET_ORCA` name another) and run as the user who holds the
panes. For tmux, the hub and the host need the
same `--instance` and `TMUX_TMPDIR`.

`agent-fleet ui` opens the same fleet in the browser: a tree of repositories, worktrees, agents
and tasks, and the Inbox where you answer agents' questions. An Inbox card shows the question
(a long one under its task's title, with its lists on their own lines and the closing question set
apart), its
context with its links, the options (a list above the field, one row each with its number, `label — detail`
with the detail under the label, the recommended one marked at the row's end), and any pictures the asker attached
(`agent-fleet ask --image <file>`); a note typed in the box goes out with the option you pick, and
⌘+Enter (Ctrl+Enter off a Mac) sends it as your answer on its own.
On a card that asks for merges the asker can mark which option is your yes; pressing that option, with
no note, approves the merges the card names, each at the commit it had then. A note with it is no
yes yet: the asker does what you wrote and asks again. The asker marks it with
`agent-fleet ask --merge-yes "<that option>" --head <owner/repo>#<n>@<full sha>`, one `--head` per
merge.
It also names the lead who runs the work, with a link to its issue or PR (`--lead`, `--ref`);
when no lead is known it names the asker. "For: <goal>" under it is the goal of the question's
task, a link to its page. A mark beside the name is that agent's state, the same
shapes as in Panes and in the Agents and Tree tables: a spinner while it works, a question while it
waits for a person, a check when done, a ring when idle, a triangle when stuck. A name whose agent
has a terminal in Panes is a link to it; Alt+O on the card in focus goes to the lead's when the card
names one and else the asker's. A Kanban card has **Open pane** for its agent.
Under an agent's name on the Agents tab a line says what it runs on, and so do a task's
**Details** on Tasks and its Kanban card, of the agent that works on it: `Claude Code · Opus 5.6`.
The model is the one it wrote most with on the newest day its host counted [tokens](#tokens) for
it, so an agent whose helpers wrote more than it did shows theirs. With no count, the profile stands
in its place: `Cursor · profile fast`.
On the board's other tabs, and on the Goals tab, an agent's name opens its pane in Panes; an agent
with no terminal there opens its row in Agents (`#agents/<agent id>`), and the name of one that is
not up is plain text. On Tasks and Kanban, "For: <goal>" under a task opens its goal; on Tasks the
number of a task's blockers opens their words. A task's name on either opens the task's own page
(`#tasks/task=<id>`), also for one with no web address; an issue's or a PR's address is the link
under the title there. The page shows the task's state, owner and lead, what was asked about it with
the answers, and a field to write about it. What you write goes to the owner while it is up and the task has not ended, else to the lead,
else to the coordinator: the line beside **Send** says to whom and where an answer comes, and above
the field stands how far your words got, for about a day after they were read. An owner or a lead
answers with a card or in its pane, the coordinator with a report in the Inbox.
On Findings a finding's subject opens that agent,
task (`#tasks/task=<id>`), worktree (`#worktrees/<key>`) or resource (`#resources/<key>`). An
address that names something no longer there says so.
Tasks calls a task nobody started "Not started" and shows the open ones and the last week's failures;
**Show ended** adds the others that ended. On Kanban a lead's card names the goal it leads. Findings says of each kind what it means and
who does what in one line; **Details** under a finding holds the rest of that kind's words and the
program's own text of it. Agents' CPU and memory
are on Hosts, and there too the hub's "events in the log" and "followers" are behind **Details**.
Worktrees lists above the trees what only you can decide, each with the last agent that had the
folder, that agent's goal and what removing it would lose ("not known" where the host's counts do not
say), and what the fleet tried to remove and could not; what it keeps on purpose is folded under the
trees. While questions are open, the browser tab's title starts with their number
and its icon carries a dot.
A finding only you can handle (`agent-fleet doctor`) stands as one line above the questions, and
above every other tab but Findings, with **Open** to that finding (several: one line with their
number); it is not in the Inbox's number. On Findings a bug the fleet caught in itself has
**Report it**: a new issue on agent-fleet's GitHub page with fixed words that name the case and
nothing from the finding itself. You add what you may share and send it yourself. Above the other tabs, one line each also stands
for an agent that waits for you: stopped at a prompt in its terminal, or with a question for you
that has no card. A question between agents has no such line.
Under each question a small line says why you are asked (`agent-fleet ask --rule <name>
--why <sentence>`, the name from a fixed list: another raises no card, and `ask` prints the list
with the command to run again; `other` is for what none of them fits); the rule links to the
project's Rules where the hub's machine has the repository. While words or files stand unsent in
the field, **Not sent yet** says so beside **Send my words**. Where the question is not yours to
decide, **Send it back: <name> decides** (an implementer's lead as it runs now, else the asker; with
that one gone, the next one up) answers it with "Decide this yourself" (words you typed go with it),
closes the card and has Undo. Whoever decides is told to decide by their lead's rules, that what
those rules keep for you stays yours, and not to raise the same card again; an asker who is not that
one is told to wait. A question the card passed on is kept as "Sent back: <name> decides". It is no
yes to anything. The button
stands only on a card an agent raised under `my lead cannot decide this` or `product choice`; a
merge approval, money, access, any other or no rule, and a host's escalation have none. Such an
answer is marked as a question that should not have come (`avoidable` in `agent-fleet ask log`);
no other answer says anything about that, so nothing adds to the "needed" count since #2881.
Before it a tick that was on until taken off marked every answer, "avoidable" also when nobody
touched it. A card that asks for a merge marks the option that is your yes (`ask --merge-yes
"<option>" --head <owner/repo>#<n>@<full sha>`): pressing it approves exactly those merges at those
heads, any other answer none. When the answer came in chat, `agent-fleet ask withdraw <id> --reason
<why> --answer <what was said>` keeps it. With `--from-now-on` (also on `goal decide`) it is marked
as holding from now on, and only such notes, and those written before the mark, stand open under
**What you told your leads** on the Goals page; the rest are under **All notes**. A note that
corrects or changes a marked one is marked too. When someone else than the asker writes it, the hub
tells the asker those words in the same step. That does not close another agent's card that has a
command, comes from a host, or is about a new goal, a merge, a deploy, money, deleting, sending
outside, access or a login, personal or customer data, the fleet's settings or guards, or names no
rule the fleet knows: such a card waits for your press on the board.
What was decided before is found with `agent-fleet decisions <words>`, and `ask` shows it to an
agent before it raises a question: a repeated question, or a second card within an hour on an
issue already answered, is refused unless the agent says what changed (`--new-fact`, shown on the card). When
you answer only "already decided", the agent's lead is told to find the decision, so it does not
come back to you.
A command you are to run (`agent-fleet ask --run "<command>"`) stands under the context in its
own block, with the machine it is for and a **Copy** button (`Y` on a computer); over plain http
from another machine the browser gives no clipboard, and the press selects the command instead.
A command written into the question or the context by other means is found by rules and set as
code; it gets the same block where its end is certain: in backticks or quotes after "run" or a
colon, or running to the end of its line with no other words. The block stands under the line
that introduced it. A command that line forbids ("do not run") is never offered.
A question whose asker is down,
with no agent renamed or handed over into its place, moves to a last section, "The agent that asked
is gone", unless it blocks work; its card says who gets the answer. `ask` takes a question of at
most 300 characters: put the facts in `--context` and the choices in `--option`. It refuses a
`--context` line over 280 characters (links not counted) or with two links: write one item per line
with `- `, the link inside its item. The card shows a GitHub pull request or issue address as `#n`
(`owner/repo#n` when the card names more than one repository) and another address as its host and a
short path; the tooltip has all of it. `owner/repo#n` written like that is a link too. The
hub prints the Inbox address for each new ask, and with `[hub] open_asks = true` in its machine's
fleet.toml it opens the page in that machine's browser. Add `[hub]` only after every machine runs a
binary that knows it: an older binary refuses a fleet.toml with a table it does not know, so
remove the table before you roll a machine back.

`[hub] pane_message_field = true` puts a message field under the terminal of the Panes tab on a
computer, with its shortcut Alt+I and its line in the `?` list. It is off by default, so the
terminal has the height; a phone, and a touch screen without a mouse, have the field either way.
The hub reads it when it starts: restart the hub, then reload the page. A binary from before this
key refuses a `[hub]` that has it, so remove the line before you roll a machine back. With the field
off, a message left unsent in it is offered once above its terminal, to paste or to drop.
Shift+Enter in the terminal makes a new line in a program whose input box takes one (`newline` in
[EXTENDING](EXTENDING.md#an-agent-program)).
Enter pressed in the terminal while a file uploads waits for the file's path, with what is typed
after it behind it. Escape, Ctrl+C or removing the file takes that Enter back (such an Escape or
Ctrl+C does that alone: the program does not get it), and an upload that
fails sends none.

A new goal begins with questions to you. The coordinator gives it a lead of its own, and before
any work that lead asks you in rounds, on the goal's page (your Inbox leads there). Each question
has options and a recommendation; you can write an answer of your own, or take **All as
recommended**. When nothing is open the lead writes what the goal means, when it is reached, the
form of the solution, what is not wanted and the open risks, and you press **Yes, that is it** or
**Not yet**. Until your yes the program starts nothing new on the goal: no new task, and no task or
agent for anyone but its lead. For a small goal, press **Start without questions**. **Change**
asks you first, and pauses a goal that has these stages; a paused goal starts nothing new, and what
runs goes on. Goals already open go on as before. The lead reads the rounds with `agent-fleet goal interview
<goal>`. The method is that of `grilling` in [mattpocock/skills](https://github.com/mattpocock/skills)
(MIT), in our own words.

**Start new**, on every tab's title line, gives the fleet new work (`C`). It opens a window that
asks "What should the fleet do?": what you send reaches the root coordinator as a `TASK` from
`human:board`, and the coordinator decides who does it. ⌘/Ctrl+Enter sends, Enter makes a new line.
A press on one of the three examples puts its text in the field and sends nothing. The window closes
once the hub has the task. When the Inbox has no questions the same prompt is the page, and `C` goes
to its field. The Inbox lists the last three tasks sent, each with a mark and a word for delivered
and read. Under a report stands the card it speaks of, a link while it waits and with your answer
after, where the report names the card's id, or the card is of a task of that work and was raised
before the report; **Reply** opens a field that sends your words on it to the coordinator.
Under a line stand the agents started for it, each with its machine and state, linked to the
Tree; with all their tasks done it says so, and 10 minutes later it leaves the list. When the work has ended the coordinator reports once (`agent-fleet tell human:board DONE press:<press> "…"`), also for a task it found done already or needless: the words stand under the line, two lines of them until **Whole report**, and the line reads `Done` or `Failed` as the tasks ended, `Answered` where no task was made or one is still open. It then stays a day unless cleared, also if it had left the list; a report is taken for up to 7 days after that. One with no
work seen for it leaves a day after it was read. The × on a line clears it at once, in every
browser; the work goes on, and an older one may come into the three that are shown. One not delivered in 10 minutes says so. With no coordinator up the
prompt says so and keeps your text.

Over the lists one line counts the goals that move, wait for you, are stuck and are paused. Each
goal has a bar, a part a task (past 20 a block a kind): done, with an agent, for you or held, not
begun; and one line under its words says why it moves or does not, the first that fits of: what
waits for you, its pause, before your yes what its lead does, who works, when a lead with a task of it was last at work, whom outside it waits for, why its agent rests, what blocks
it, work handed in that waits for the merge, an agent with several tasks, work that nobody does. The
mark beside the goal says the same: it turns only while the goal moves, is a red triangle where it
is held, a circle where it stands for another reason. The line leads to the goal, where you answer.
So does **Start it?** of a proposed goal. A project's **Decisions** and, where its Rules screen
answers, **Rules** stand beside its name. By project, a goal whose lead is gone or missing has
**Give to another** or **Give to a lead**, the window of the goal's page. The row then names the new
lead, or says when the coordinator was asked for one.

**In order** begins with **Needs you** and a number: what waits for you over all goals, and from work
with no goal, whatever the filter says. Each line has one button. A question opens there as its card
in the Inbox, with Undo; a goal that asks to be changed or closed opens with the buttons of its page;
a wait leads to its pull request or its goal. With nothing it says "Nothing needs you". The goal's own
row has a line that leads up to it. New goals that wait for your first yes are not counted, as in the
Inbox's number: a quiet line says how many there are and leads to **By project**, and while there is
one the page does not say that nothing needs you. Nor does it while a goal below has a step of yours
with no question: "1 goal below waits for you" stands there instead, and leads to that goal.

Under it, **Waits outside the fleet** says how many things outside hold how many tasks, over all goals
and work with none. Opened, each is headed by the owner it was recorded with (`block --owner`), with
when somebody looks again. A wait with a time and no owner is under "Days that must pass first".

Below, **In order** lists the goals as the queues take them: the projects you put in order first, then the
order of goals. A goal is headed by a short name made of its id, or its first words where the id says
nothing. Its lines say what needs you, whether it moves or stands still, and what it waits for outside.
What an agent recorded as your step (`block --owner human:operator`) with no question stands there as
"Needs you" too. It has no button, and neither the number on top nor the Inbox's counts it. **By project**
and **By lead** say it as "Waits for you", and the line over them counts its goal.

A goal opens to its tasks in groups, and a group with nothing in it is absent:

- **Waits outside the fleet**: what holds which task, and when somebody looks again. **It has happened…**
  and **Go on without it…** open a field with those words, which you may change; **Send** gives them to
  who has the task, else to the task's lead, else to the coordinator: the field says
  to whom. So does "No day is set to look again", which asks for a day.
- **In work**: who is at work on which. Tasks whose agent rests are one line that opens.
- **Waits for our own work**: another task, an agent, or nobody named ("not said for whom"). Tasks with one
  reason are one line that opens, as are those past their date and still held.
- **Not started, in this order**: what nobody has begun; the first says whose next task it is.

Times are in the zone of your browser. A title over 60 characters is cut at a word here; the task's own page
has the whole. `task add --title` of a new task and `task rename --title` refuse a longer one.

A pin marks what you placed. The arrows move a goal or a task one row; on a phone they show after **Change
order**. What you move stays where you put it: an agent's later move cannot carry anything past it. An arrow
does not take a goal past a project's place; **Order of projects** changes that. Under a filter there are no
arrows, and a goal opens by itself where only a task of it matches.

A goal's page starts with one sentence and one action. A wait of yours is said in its own words,
and a **Next** line says what to do: look at its pull request (**Open PR**), else tell the lead in
its pane (**Open pane**) or in its window on a named computer; with no lead, give the goal to a new
one. A question of yours has **Choose**; a gone lead, and a goal with no lead yet, have **Give to a
lead** (the second also says when the coordinator was asked for one); words you have not accepted
have **Yes, start**. With nothing of that it says "Nothing waits for you." and the lead's last
`goal said`. Under it, **Where it stands** draws each task once on the way to
reached: done, what waits for you, is in work or is held, and not started. The arrows mean only that
way; they are no order among the tasks. A task that waits for you is not counted as in work. With a
wait or a question of yours and nothing in work, the middle reads "The goal is on hold". The last
box of a reached goal says when it was reached, of a dropped one "Dropped". On an open goal,
**Talk with the lead** follows: your words and the lead's answers, and a field. The page says who
will get your words before you send them, the lead or, with no lead at work, the coordinator, and
under each how far it got. The lead answers with `goal said`, at most 300 characters each. Then come the decisions, who answers, links and what waits
for others. What the agents wrote to each other is folded at the foot (**Answer it yourself** steps
in). **Add a link** is under **Change**. For a repository connected on the hub's machine there is
**Rules**. That page, "Rules of <repository>", shows who says yes to a merge and who decides what,
and you set both there: for a merge, choose and press **Save**; **Change** on a row says who decides
it, you or a lead. Saving is your yes, and where it depends on the repository's file, **Save** opens
a pull request there. A yellow box says when the repository asks for a softer rule than yours. Once
[`[classes]`](#a-model-by-the-size-of-the-work) is set, it also lists the model that the project
lead, a goal lead and a reviewer start on; an implementer's the lead picks by the task.

A new fleet's Inbox also lists **First steps**: this machine reports, a repository is connected,
the coordinator is up, the first agent has been started. The first open step shows the command for it.
A step stays ticked once the log has it, and the list is gone for good when all four are.

The menu at the left lists Inbox, Goals, Panes, Agents and Rules; the other tabs are folded under
**Work** and **Health**, and the group of the tab you are on stays open. Only the Inbox has a number.
A red dot says that there is something to look at: a goal that does not move or has no lead, a
blocked agent or task, a finding only you can fix.

**Rules** (`#rules`) is one table of every project with a goal or open work: who says yes to a merge there,
who decides what a user sees, a deploy and the shared test server, and who leads it. A project that
cannot be read says why in its own row. A project's name opens its own screen, `#rules/<project>`
(`#goals/rules/<project>` opens it too). The models each role starts on stand once
under the table, the same in every project; a repository that sets one itself is named there with
its file.

On a project's screen **Change** on a row says who decides it, you or a lead; where the lead's line
depends on the repository's file, **Save** opens a pull request there, and saving is your yes to it.
The row then says what comes of it: that the lead decides once the pull request merges, that the
merge waits for you, that the pull request changed or was closed. **Change** beside Models sets the
class each role starts on, for every project of this computer. On the goal page, **This was mine to
decide** beside an answer a lead gave asks what it should be: **Send** tells the lead your words;
**Leave it, but ask me next time** keeps the decision. The old one holds until the lead changes it.

Work an agent proposes waits under **Proposed by agents** at the end of the Inbox, the newest three
and how many more each project has, outside the Inbox's number: nothing waits for it. **Start it as
a goal** opens its words to change, then **Start** makes the goal with your yes and tells the
coordinator to give it a lead; **Drop the goal** drops it again while no lead has it; the proposal stays decided. **No** turns it down.
The same cards are on the project's page of proposals. A project named on a card opens its goals.

On a phone (under 768 px wide) the menu gives way to a bar at the bottom: Inbox, Goals, Coordinator,
Panes and More. More lists Rules, then the other tabs under Work and Health, then sign out and the
live status; light or dark is the button on the page's title line, beside Start new. A phone also has
its own look: neutral
greys, the system font and larger controls.

The Inbox on a phone is a list: the tasks you sent, then "Needs you" (a row per question, per
proposed goal, and one for each question the coordinator was reminded of and has not answered),
"Working"
(three agents and a link to the rest) and "Stuck". A row opens its question on a screen of its own,
at the card's address `#inbox/<id>`, with the same list of options at the bottom, each row a finger high,
and under it a field for a note or your own answer. After an answer the list says
what you chose, with Undo. The list has no filter.

## Configuration

Flags or environment:

| Variable | Flag | What |
|---|---|---|
| `AGENT_FLEET_INSTANCE` | `--instance` | Which fleet (default: in a herdr pane, the instance named after the session if there is one, by its `fleet.toml` or its `hub` file; else `default`). |
| `AGENT_FLEET_HUB` | `--hub` | The hub's URL, or several of the same hub, comma-separated: the first that takes the token is used. An older binary reads a list as one broken URL: set a list only on a machine whose binary has it, and go back to one URL before a rollback (default: the one this instance's hub wrote; for the default instance else `http://127.0.0.1:7710`). |
| `AGENT_FLEET_HOME` | | The instance's data directory: hub log, token, spool, replica. |
| `AGENT_FLEET_TOKEN_FILE` | `--token-file` | The bearer token (default `<data dir>/token`). |
| `AGENT_FLEET_AGENT` | `--as` | Who is writing, `agent:<host>/<session>/<name>`. Derived inside an agent's herdr pane; set by the spawn in an Orca pane. |
| `AGENT_FLEET_PROJECT` | `--project` | Project for events that name none (default `default`). |
| `AGENT_FLEET_HOST` | `--host-name` | This machine's name in ids (default the hostname). |
| `AGENT_FLEET_CONFIG_DIR` | | Where the instance's `fleet.toml`, `brief.md` and `rules.md` live. |
| `AGENT_FLEET_GH` | | The `gh` binary to run. |
| `AGENT_FLEET_DEV_SHARED` | | Where `dev` publishes each user's slots (default `/var/tmp/agent-fleet-dev`). |

The default data directory is the platform's (`~/.local/share/agent-fleet` on Linux).

**Instances.** One machine can run several fleets, one per project or product. Each instance has
its own directory (`instances/<name>` under the data directory), so its own hub, log, token,
spool and replica, and its own `fleet.toml` and connected repos (`instances/<name>` under the
config directory). Two hubs on one machine need two `--listen` ports. A host serves one instance
and one herdr session. In a herdr pane, commands default to the instance named after the session
where this computer has one (its `fleet.toml` or its `hub` file; the file alone counts for the
session that the default instance's `fleet.toml` names). Until the hub of a named instance
has started, its commands stop and say so; they never go to the default one. For an instance whose hub is on another machine, a host given
the address (`--hub`, `AGENT_FLEET_HUB`) writes that file once the hub has answered, unless there
is one; without a host write it by hand: one line, the hub's URL. When the hub's address changes,
write the new one into it: `doctor` names a file whose hub does not answer while the host's does
(`hub-file`). `agent-fleet instances` lists them, and `agent-fleet tui --all` shows them all on one
screen.

A spawn does not cross instances: `spawn --host <h>` refuses a host this instance's hub has no
report of (#736). To move work to a host of another instance, run the spawn from a lead of that
instance (`--instance <name>`).

**Several machines.** Run one hub. Bind it to an address the other machines reach, plus
loopback (`--listen 127.0.0.1:7710 --listen <address>:7710`); it refuses `0.0.0.0`. On each other
machine run a host with `AGENT_FLEET_HUB=http://<address>:7710` and a token file: a copy of the
shared token, or better a token minted for that host (see [SECURITY.md](../SECURITY.md)).
[Add a second machine](START.md#steps-for-the-agent-a-second-machine) has every step, from one
pasted text, with an SSH tunnel so that the hub stays on loopback.
If the hub machine's address can change, give every address it may have, comma-separated
(`AGENT_FLEET_HUB=http://<address>:7710,http://<other address>:7710`): the host and the commands
use the first that answers with their token, and look again when it fails. The token is sent to
every address in the list, so list only addresses of your own hub.

From another machine the commands fetch the fleet's state compressed, through a tunnel too. On the
hub's own machine they fetch it plain, which is faster there.

### Pay with an API key

A profile can run its program on a provider's API key in place of your subscription. An API key
is not an agent: the profile names the program (`claude` or `codex`), the provider's address and
model, and the file that holds the key. `docs/fleet.example.toml` has ready OpenRouter profiles
for both programs, commented out.

1. At [OpenRouter](https://openrouter.ai), make a key for the fleet alone and give it a spending
   cap.
2. On each host that runs such an agent, put the key in a file only you can read, without it
   passing through your shell's history:

   ```sh
   mkdir -p ~/.config/agent-fleet
   (umask 077; cat > ~/.config/agent-fleet/openrouter.key)   # paste, Enter, ctrl-d
   ```

3. Upgrade every host and CLI, then uncomment a profile in `fleet.toml`.
4. Give the profile's own config directory what yours has, then run the program in it once.
   For the claude profile, on each host:

   ```sh
   mkdir -p ~/.claude-openrouter
   # your settings, without the three keys that would replace the profile's address, key or model
   jq 'del(.env, .apiKeyHelper, .model)' ~/.claude/settings.json > ~/.claude-openrouter/settings.json
   CLAUDE_CONFIG_DIR=~/.claude-openrouter herdr integration install claude
   ```

   The fleet's own hooks (the kill guard, signals, unread tells) and status line need no step: a
   spawned claude gets them from the fleet, whatever its config directory. herdr's hook and your
   `permissions` and `autoMode` rules are read from that directory, so without these lines a
   restart cannot resume the agent and your deny rules do not apply to it. Run these lines again
   after you change those rules. A `claude` you start by hand reads the whole file, and an `env`
   or `apiKeyHelper` in it wins over your shell's variables; a spawned one reads only the parts
   named here. Then, in a checkout of each repository, get through claude's
   first-run screens and trust the folder:

   ```sh
   CLAUDE_CONFIG_DIR=~/.claude-openrouter ANTHROPIC_BASE_URL=https://openrouter.ai/api \
     ANTHROPIC_API_KEY= ANTHROPIC_AUTH_TOKEN="$(cat ~/.config/agent-fleet/openrouter.key)" claude
   ```

   For the codex profile, whose directory must exist:

   ```sh
   mkdir -p ~/.codex-openrouter
   CODEX_HOME=~/.codex-openrouter herdr integration install codex
   CODEX_HOME=~/.codex-openrouter OPENROUTER_API_KEY="$(cat ~/.config/agent-fleet/openrouter.key)" \
     codex -c model_provider=openrouter -c model_providers.openrouter.name=openrouter \
     -c model_providers.openrouter.base_url=https://openrouter.ai/api/v1 \
     -c model_providers.openrouter.env_key=OPENROUTER_API_KEY
   ```

   Trust herdr's hook when codex asks.

5. `agent-fleet spawn <issue> --profile openrouter`.

`env_file` is read by the pane's shell, so the key is not in `fleet.toml`, on the screen, in the
shell's history, in an event or in a process's arguments. It does not protect the key from the
agent: see [Security](#security). A pane herdr restores after a restart of herdr is a fresh shell
without the profile's variables, and a T3 Code agent has no shell, so a spawn with `env_file` is
refused there.

OpenRouter guarantees Claude Code only with Anthropic's own models. Codex says at its start that
it has no metadata for an OpenRouter model name; it runs with defaults.

**Money.** A profile with `env_file` is not counted with your subscription: its quota account is
the key file, `key@<path>`, shared by every profile that names it. For an OpenRouter profile each
host that has the file asks OpenRouter every 5 minutes what the key may still spend; the quota
list and the board say `$12.34 left`, or `no limit set` for a key without a cap. With nothing
left, or when claude reports `API Error: 402`, the profile takes no spawn and a stopped agent
moves to its `on_quota` profile, as at a usage limit; with no `on_quota` its lead is told. An
agent refused like this with nobody above it and no `on_quota` to move to, as a coordinator, is a card in your Inbox with the
refusal's own words; it goes once a turn of the agent ends. The
balance of the OpenRouter account itself is not readable with an ordinary key: a capped key on
an empty account shows money left until a request is refused. For another provider the account
is separate, and no balance is read.

A key with money left can still be refused, when what is left is less than a request may cost
(`you requested up to N tokens, but can only afford M`). The fleet sees that at the refusal, not
before it. The key of a coordinator started by `agent-fleet coordinator claude` is read by no
host: only a profile's `env_file` names a key to the fleet.

### Run on Orca

A host runs its agents in herdr by default. To run them in Orca instead, set `mux` at the top of
the machine's `fleet.toml` (only the machine's file sets it):

```toml
mux = "orca"
```

Then start the host without a herdr socket: `agent-fleet host --session <name>`. The host talks
to the Orca runtime through the `orca` CLI (`orca-ide` on Linux), so Orca must be running: the app,
or headless `ORCA_SERVE_RUNTIME=orcad orca serve`, or `orca serve service install` for a login
service. On macOS the default `orca serve` (Electron) may stop by itself; the `orcad` runtime
stays up.

On Orca a spawn's new worktree is an Orca worktree (Orca places it); an existing tree's
repository is added to Orca and set to show trees Orca did not make. The host titles its
terminals `fleet:<name>`. A terminal without that prefix has no fleet name: one where Orca
detects an agent still shows up, under its terminal handle, as an unnamed herdr pane does. Orca
pushes no events, so the host polls it. A spawned agent's pane gets `AGENT_FLEET_AGENT` and
`AGENT_FLEET_INSTANCE`, since Orca has no `HERDR_*` env for the CLI to ask.

Spawn, presence and `ps`, tells, screen reads and retire work on Orca. Still herdr only: `hook`
commands (so no mailbox doorbells: a busy claude agent still gets a tell typed, as claude
queues typed input, but a busy agent of another program waits until it is at its prompt),
`adopt`, `coordinator rotate`, `tui` focus, and the sweep's worktree labels. Orca lists no shell
pid, so the host knows one only for terminals it made since it started: after a host restart,
the watch cannot attribute an older Orca pane's processes. The issue,
[#626](https://github.com/kirmalyshev/agent-fleet/issues/626), has the full mapping and its gaps.

### Run on T3 Code

[T3 Code](https://github.com/pingdotgg/t3code) runs the agents itself, not in a terminal. To use it
as a machine's multiplexer, run a T3 Code server on that machine (`t3 serve`), add the repository as a
project (`t3 project add <checkout>`), mint a token (`t3 auth session issue --subject mcp-client
--token-only > <file>`), and set in the machine's `fleet.toml`:

```toml
mux = "t3code"

[t3code]
url = "http://127.0.0.1:3773"
token_file = "/path/to/token"
project = "<the project's id>"
```

Each spawn makes a git worktree under the host's data dir and a thread in it, titled `fleet:<name>`.
The host records every thread it launches in `t3code-ledger.json` there and reads, prompts, stops
and archives only those: your own threads are never touched. Closing an agent interrupts it and
archives its thread; the thread's history stays in T3 Code. The model comes from the profile's
`--model`, else the first T3 Code lists; only `claude` and `codex` start. The agent has no shell: the
profile's `env`, `unset` and per-launch `args` do not apply (set them on the T3 Code provider
instance), and its fleet identity is in its brief. One project is one repository, so a spawn in
another repository is refused by T3 Code. The token's access is `approval-required`, so an agent
asks before it acts. `pane.read` is the transcript, and there is no pid, key or screen.

A run can fail with T3 Code running well, for one when the provider is signed out. A spawn whose
first run fails ends with exit code 1 and T3 Code's reason. An agent whose run fails later shows as
`idle` with `error` under STUCK; the reason is in `agent-fleet tui` on that agent and in the tell
its lead gets. Sign the provider in, then send the agent a message to start a new run.

`npm install` puts `t3` in the npm prefix's `bin` directory (`npm config get prefix`, then `bin/`),
which a user prefix does not put on `PATH`: run it by that path or add the directory to `PATH`.

To try it on a throwaway hub first, give it its own port, data dir and T3 Code `--base-dir`, and
never reuse the live hub's. Besides the `mux` and `[t3code]` lines above, its `fleet.toml` needs:

```toml
[repos]
"<owner/repo>" = "<path of the checkout added as the T3 Code project>"

[profiles.<name>]
kind = "claude"
prefix = "t-"

[[rules]]
profile = "<name>"
```

Start the hub with `agent-fleet hub --listen 127.0.0.1:<port>` and the host with
`agent-fleet host --session <name> --repo <owner/repo>=<checkout>`; both need `AGENT_FLEET_HOME`,
`AGENT_FLEET_CONFIG_DIR` and `AGENT_FLEET_INSTANCE` set to the test's own. A command typed outside
an agent pane also needs to say who is writing: `AGENT_FLEET_AGENT=agent:<host>/<session>/<name>`
or `--as` on each command, or it stops with `who is writing?`.

`agent-fleet found` (`--json` for an agent) lists the agents that run already and the fleet does
not know: the chats of every T3 Code project that are not in this host's ledger, and the programs
the hosts' scan sees, newest change first. A chat and its own program on this machine are one entry, when one
process alone can be that program: it runs the chat's program, is in no terminal pane, and names the
chat.
It only reads, and asks T3 Code for no text of a chat. A machine that does not
run its agents on T3 Code is asked for its chats too when its `fleet.toml` has the `[t3code]` table;
without one the answer says that T3 Code was not asked. A program on this machine that sits in a tmux
pane or an Orca terminal says which one and its title: the tmux server by its socket, the pane by its
number, an Orca terminal by its `paneKey`. No text of a window is read.

A T3 Code chat of Claude that `found` lists can become an agent of the fleet, on your yes and on
nothing else. `agent-fleet found --propose <task> --chat '<id> <started> <name> <owner/repo>
<profile> <lead>'`, once for each chat, raises a card that says what changes: the fleet writes a
short line into the chat when a message waits, the chat reads other agents' messages and may act
on them, and one with full access asks you nothing first. After you answer `Take them in`,
`agent-fleet found --take <id>` with the same parts and `--card <ask>` takes each one in (see
`found --help`). `agent-fleet found --release <name>`, on the chat's machine, gives it back.

A chat taken in keeps its own settings. In a chat of yours that was not started from a terminal
pane, the fleet's guard against a raw `kill` holds only if the chat's project has that hook.

The card on a phone:

<img src="images/take-card.png" alt="The card that asks to take two T3 Code chats into the fleet: each with its title, folder and access, then what changes, and the answers Take them in and Leave them" width="390">

### Run on tmux

To run a machine's agents in tmux, set `mux = "tmux"` at the top of the machine's `fleet.toml`
and start the host without a herdr socket: `agent-fleet host --session <name>`. The host runs
its own tmux server, `agent-fleet-<instance>` (`tmux -L`, without your tmux config), never your
default one, and the session there is the fleet session. Watch it with
`tmux -L agent-fleet-<instance> attach -t <session>`. The server stays up when its last agent
goes, so it never hands out a pane id twice; stop it with
`tmux -L agent-fleet-<instance> kill-server` once the host is stopped.

A spawn opens a window per agent and marks it as the fleet's; the host closes only such a
window or its panes, never one you opened in the session. A new worktree is made where herdr
makes its trees (`[worktrees] directory` in herdr's config, else `~/.herdr/worktrees`). tmux
knows no agents: the agent is the agent program in the pane's process tree, its name a pane
option the host sets, and its state what the screen shows (claude's input box is idle, its
interrupt line working, a dialog blocked; another program's own screen reader where it has one;
else unknown). tmux pushes no events, so the host polls it every 2 s, as on Orca, and a spawned
agent's pane gets `AGENT_FLEET_AGENT` and `AGENT_FLEET_INSTANCE`.

Spawn, presence and `ps`, tells, screen reads and retire work on tmux. Still herdr only, as on
Orca: `hook` commands, `adopt`, `coordinator rotate`, `tui` focus, and the sweep's worktree
labels; tmux has no agent session ids, so an agent is never resumed. The issue,
[#537](https://github.com/kirmalyshev/agent-fleet/issues/537), has the mapping.

**Check presets.** The host knows nothing about any one toolchain until a project asks. It
measures only the caches every toolchain fills (`~/.cache`, `~/.npm`, `~/.bun/install/cache`,
`~/.cargo/registry`, `~/Library/Caches/agent-fleet`) and treats no process as a device tool. A
project turns a compiled-in preset on in its `fleet.toml`; a host applies it when any repository
it serves does:

```toml
[checks]
ios = true
```

`ios` adds the iOS caches (`~/.maestro`, `~/Library/Caches/ms-playwright`,
`~/Library/Developer/Xcode/DerivedData`, `~/Library/Developer/CoreSimulator/Devices`, headless
Chrome profiles) to the disk breakdown, and makes `xcodebuild`, `maestro`, `simctl`, `idb`,
`xctest`, `ios-deploy`, the libimobiledevice `idevice*` tools, the WebDriverAgent runner,
`log stream` and Maestro's `java` device tools: working while they run, and orphans once their
session or device is gone. `ios-deploy` and `idevice*` are the exception to the second: a person
runs them too, so one is reported or stopped only as a gone agent's (below).

A process an agent started and left behind is reported whatever it runs: it has no parent, is 10
minutes old and its agent is gone. `doctor` shows its command, CPU, age and the deleted files it
holds. The host stops it itself only when it is known by more than `AGENT_FLEET_AGENT` and its
cwd or the folder of a file it writes is gone; otherwise the line gives the `kill <pid>` a person
runs. `keep` silences it.

## How it works

agent-fleet is one event log. Every fact (an agent came up, a task was claimed, a blocker was
raised, a message was delivered) is a typed event. The state is computed from the events in order
(a fold), and every view (`ps`, `tui`, `ui`) is read off that state.

![The hub keeps the event log; a host on each machine sends events up and keeps a replica of the log, and watches the agents' herdr panes](images/hub-and-hosts.gif)

```
   agents ── fleet CLI ──┐                       ┌── agent-fleet host (machine A) ── herdr ── agent panes
                         ▼                       │
                 agent-fleet hub: event log ── SSE ────┼── agent-fleet host (machine B) ── herdr ── agent panes
                 (SQLite) + state                │
                                                 └── …
```

1. **Everything is an event.** An agent runs `agent-fleet task add`, `agent-fleet block` or `agent-fleet tell`. Each
   command sends one small JSON event to the hub, for example `blocker.raised`.
2. **The hub keeps the log.** It checks each event, appends it to a SQLite log, and folds the log
   into one state: who is up, who owns which task, what is blocked, which messages are not yet
   delivered. `agent-fleet ps` and `agent-fleet ui --text` print that state.
3. **One host agent per machine (and herdr session) watches herdr.** herdr pushes a status change when an agent turns
   idle, working or blocked. `agent-fleet host` turns each change into an event, so the hub always knows
   what every agent is doing, with no polling.
4. **Messages are doorbells.** `agent-fleet tell` writes a `msg.sent` event. The host agent on the
   recipient's machine types it into that agent's prompt. When it sees the agent start working,
   it writes `msg.delivered`. A message with no `delivered` is visibly lost, and the host retries
   it.
5. **Only one thing needs the hub's permission.** Claiming a task is exclusive: if someone already
   holds it, the hub answers 409. Task-ownership writes go through the same decision and never
   spool; everything else can wait. When the hub is down, the CLI keeps ordinary writes in a
   local spool and sends them later; replaying is safe because every event has a unique id.
6. **Every machine has a copy.** The host agent copies the whole log locally. When the hub is
   down, reads still work from that copy.

![A tell as a doorbell: msg.sent reaches the hub, the recipient's host types it into the pane, sees the agent start working and writes msg.delivered; the agent marks it read](images/doorbell.gif)

![Two agents claim the same task at once: the hub gives it to the first and answers the second with 409](images/claim.gif)

## How a task is routed

`agent-fleet spawn owner/repo#123` picks the profile and host from the rules in `fleet.toml`
(the machine's file, with the repository's own `.agent-fleet/fleet.toml` read over it,
[key by key](#a-repositorys-own-settings)). The repository's file is read from the base branch,
so a PR cannot change the rules that route it.

![An issue goes through the rules in fleet.toml, first match wins: label:agy to Gemini on linux-box, label:review to Opus, the default rule last to Devin; a profile at its cap hands the spawn to its fallback](images/routing.gif)

```
 issue ──▶ rules, first match wins ──▶ profile (+ host) ──▶ agent in its own worktree
                                          │
                                          └─ at its cap or out of quota at spawn time
                                             ──▶ the profile's `fallback`
```

- A rule's `match` words are compared with the issue's title and labels (`label:x` matches only a label named `x`);
  `--scope` narrows the work and never picks the worker. A rule
  with no `match` is the default and comes last. A rule with `repos = ["owner/repo"]` applies only
  to spawns on those repositories (each connected in `[repos]`), together with its `match`; with no
  `match` it is their own default, placed before the general one. An older build refuses a
  `fleet.toml` with `repos` in a rule, so set it only once every host that reads the file is updated. A rule's `host` says where the agent runs, for
  work that needs a particular machine (a simulator, say). With a list, `host = ["one", "two"]`, a
  spawn that finds the first over its limits takes another of them, also when it already waits in
  the queue. With no host named, a spawn stays on the machine you ran it on; when that one is full
  and another has room, the refusal names it and what to type. A profile can pin its own `host`
  (useful when only one machine has the program or login); the pin is strict unless an explicit
  `--host` overrides it.
- A profile is one agent program with its arguments, prefix and `cap` (live agents per
  repository), plus the shell variables it unsets or exports before the program starts. Two
  profiles can run the same program with different models, such as `claude` with `--model opus`,
  or with different accounts, such as one exporting `CLAUDE_CONFIG_DIR`.
- `profile` may be a list: the spawn takes the least-loaded profile that has a seat and quota,
  and list order breaks ties.
- A profile that no rule names is only started by hand: `agent-fleet spawn … --profile codex`.
- `--dry-run` shows the choice and why, without starting anything. `agent-fleet stats` shows how
  each profile has done, from the events the hub already logs: speed, quality, predictability.
- `agent-fleet handoff <agent> --dry-run` shows the same of a handoff: the profile, model, host and
  worktree the new agent would get, its brief and the real command's warnings, or the refusal in the
  real command's words and with its exit status. It asks for nothing and writes nothing. `--to`,
  `--worktree`, `--fresh`, `--note` and `--set` work with it. The host's limits are not known to it: the
  host checks them, and the tree on its disk once more, when it takes the request, and may still
  refuse the real one.

### A model by the size of the work

This is off until you write `[classes]` into the machine's `fleet.toml` yourself: nothing writes it
for you, and version 0.1.10 and older refuse a file that has it. Each class names profiles:

```toml
[classes]
strong = ["opus"]
medium = ["sonnet"]
cheap = ["haiku"]
```

Then an agent's role says which class it takes, and the rule's choice is cut to it. The
coordinator, the lead of a repository, a reader of a plan or a pull request and an analysis take
`strong`; the lead of one goal takes `medium`. An implementer takes the class of
`spawn --estimate`: `small` is cheap, `ordinary` (also with none given) medium, `hard` strong.
`--estimate` needs `--reason "<why>"`, and `spawn --role` names a role where the level does not
say it. `[roles]`, also in a repository's file, gives a role another class; a repository's file
never lowers a reader's. A fallback, and a handoff on an empty quota, stay in the class. A reader
is taken from the reader's class, another profile than the author's first, and the author's own
only where it alone is left. `--profile` still names
any profile, and then needs `--reason` too.

## The life of a task

![The six steps of a task: issue, spawn, work, PR with verdict, gate and merge, retire; a red gate sends the agent back to work](images/task-life.gif)

1. **Issue.** One issue, one branch, one pull request.
2. **Spawn.** The host makes a worktree and a branch for the agent, runs the `ready` hook,
   starts the program in a herdr pane with its brief: claude and codex get it in a file that
   their first message names; every other program (and T3 Code) has it typed or sent to it
   once it waits at its prompt. A start whose first message shows no turn within 20 s is left
   open, and the host's other starts go on; it leaves at most 4 open and begins none
   meanwhile. After 150 s whoever asked is told that it is not known yet: do not give the task
   out again, under no other name either, until the answer comes. The spawn ends well when a
   turn is seen, and fails when the program ends or shows a startup dialog, or after 15
   minutes, when the pane is closed: look at the worktree before you give the task out again.
   A pane that cannot be looked at then is left open: look at it, and close it, first. After a
   restart of the host no pane is closed for want of that proof: look at it, and close it
   before you give the task out again. After a compaction a claude spawned with a brief file is
   told by a `SessionStart` hook, in one line, to read the file again; it costs no turn. Every
   other program does not get that line and has only its own summary of the brief, as a claude
   has that had its brief typed, the coordinator in a chat, and an agent spawned before this;
   the file stays.
3. **Work.** The agent reports through the CLI (`tell`, `block`, `ask`); the host reports what
   it sees in the pane.
4. **Pull request and verdict.** The agent opens a PR. Only a host-spawned reviewer, a lead
   or the root, or a reviewer a lead or root spawned with the legacy `reviewer` profile ends
   it with `agent-fleet verdict <owner/repo>#<pr> READY <full head sha>`, which logs the
   `review.verdict` the gate reads and posts the `VERDICT:` comment as the trail. The host
   spawns the reviewer when the worker's profile in fleet.toml carries `review = "sonnet"`
   (or another reviewer profile). A profile without `review` gets no host reviewer at `READY`
   and `merge` owes it no review: a lead or the root decides. While a reviewer named for the PR is
   up or starting and can review it, the host asks that one once it is up and starts none of its
   own; when it cannot, or does not come up, the host sees to the review and the worker's lead
   hears why. A `READY` tell of a named reviewer that
   was started as a reviewer and owns no other task makes it no author. Any other reviewer started by hand
   with `agent-fleet spawn` is an ordinary implementer, and its review and verdict do not count
   until it is named. `agent-fleet spawn <owner/repo> --reviews <owner/repo>#<pr>` starts a
   reviewer and names it in one step. One that waited in the queue starts nobody when somebody
   else reviews that commit by then, or has reviewed it: its lead reads who. The legacy `reviewer` one, spawned in the PR's repository
   and not named, may give the verdict and nothing more, and only at the commit its task title
   names by at least 8 characters (`--title "review #<pr> at <sha>"`). Its posted review does not
   count: where the worker's profile has `review`, `merge` still waits for that reviewer.
   Without the event,
   or if the head has moved, `merge` refuses; the PR's own implementer cannot give it.
   A lead or the root can name the reviewer itself with `agent-fleet reviewer
   <owner/repo>#<pr> <agent>`: logged, never the PR's author or the one naming, and it holds
   for every later head of that PR. That agent's `review-posted` settles the review owed and
   its verdict counts. A `CHANGES` from anyone blocks the merge at that sha, and every writer's
   stays open until it is lifted or the head moves. A `READY` lifts its writer's own. That of
   the root, or of a reviewer spawned or named for the PR, also lifts the others written before
   it, except a hold (#1377): a `CHANGES` by a lead of the task or by the root, which only its
   writer or the root lifts. The author and the reviewer are told of a hold, and `merge` names
   each open `CHANGES` and what lifts it: where its writer is gone, a new reviewer (`agent-fleet
   spawn <owner/repo> --reviews <owner/repo>#<pr>`) or a new head.
   `merge` waits, before the gate, for everybody asked to review that commit who is up or
   starting and has not answered, for 30 minutes at most once that agent is up, and says for whom
   and until when (#2830). `--skip-review <reason>`, or retiring that reviewer, goes on at once. A
   batch leaves the PR out instead.
   A review or a `CHANGES` that comes after the merge does not undo it, but is not lost: it is
   kept with the PR, and the author's lead and whoever merged it are told of the findings.
   Whoever sent the last `READY` hears once how the PR ended, merged or closed, at which commit and
   by which agent or outside the fleet, also in a repository with no CI (#3051); not of a merge it
   asked for itself.
   A lead or the root that sent the `READY` tell on its own PR, one no worker announced, is its
   author: neither it nor the agent that replaces it can approve it (#1265). A lead that passes
   its worker's `READY` on still can. Before the worker told it, `tell` refuses the lead's `READY`
   when the head was in the tree of exactly one running worker below it, in the last day, and
   never in the lead's own: that worker sends it (#2252). When nobody sent a `READY` tell on a PR (a person's or a
   bot's, say), its author is not known, and a lead's or the root's verdict counts only once
   another lead or the root has named it the reviewer; `merge` waits for a reviewer started or
   named with one of the two commands above.
5. **Check and merge.** `agent-fleet merge` runs the repository's gate, then squash-merges. A
   red gate makes `merge` refuse and print the gate's output; the lead sends the agent back to
   step 3. Two settings you write into `fleet.toml` yourself ask for more: `[review] readers = 2`
   wants posted reviews of that many agents
   ([PROTOCOL](PROTOCOL.md#what-a-repository-adds-to-the-check)), and `[merge] mode` can ask for
   your yes, or keep the fleet from merging at all
   ([PROTOCOL](PROTOCOL.md#who-says-yes-to-a-merge)). Version 0.1.10 and older refuse a file with
   `[merge] mode`, but ignore `[review] readers`, so a merge run there goes on one lead's word:
   run merges on a host with 0.1.11 or newer.
6. **Retire.** Closing an agent's task lets the cleanup close its pane and remove its worktree.
   An agent that has stood at its program's permission prompt for 10 minutes, with no open task
   and nothing that is not pushed, goes too: nothing it was sent can reach it there. Where you
   began that turn yourself, only its lead closes it.
   By hand it is `agent-fleet retire`, a person's command; an agent runs it only with the person's
   yes. Uncommitted work is saved as a patch before the worktree goes; where a patch cannot hold it
   the worktree stays and the lead decides. Only a person deletes it.

**When a task ends and its issue stays open** (#3172), a part of the work may be left. While an open
pull request or another open task names the issue, `agent-fleet task done <task>` is the whole end.
Else it ends the task too, and prints three commands, one of which says what is left:

| What is so | Command | What it does |
|---|---|---|
| Nothing is left | `agent-fleet task done <task> --all` | closes the issue; with `--no-code "<why>"` for work that changes no code. While an open pull request or another open task names the issue, it stays open |
| A part is left | `agent-fleet task done <task> --rest "<what>" --due 2026-03-02T03:00Z` (or `--after <task>`) | makes a task of that part on the same issue, under the same goal, with no owner. On a closed issue it writes nothing and names two ways, as the fleet ends each open task of a closed issue |
| It will not be done | `agent-fleet task done <task> --given-up "<why>"` | cancels the task and closes the issue as not planned; only for the task's lead or the coordinator. The reason stays in the fleet and is not put on the issue |

They also work once the task has ended. `agent-fleet task show <task>` shows what was said. When a rest
could not be written, the command ends with an error and prints the one that writes what is missing.

**Later.** `agent-fleet task due <task> <time>` (or `task add --due`) says when a task is due,
`--clear` that it no longer is. From that time its owner is rung once a day while it is open. Due
tasks that nobody holds, or a person does, go to their lead, all in one message a day, which says of
each whether anybody has begun or who holds it. A yes on a card makes no task yet: the lead that asked makes it in the same turn, with
`agent-fleet task add <task> --queued --due <time>`.

**When a task waits** (#3241), `task ls`, `ps`, `agent-fleet tui`, the board's Tasks and Kanban
say for whom, and `task show` says it in a whole sentence. The state reads `waits` in place of plain
`working`, but for an open question while its agent works: a question stops no agent. It is read
from what holds the task: an open question, a blocker, or a task before it. Name the party of a
blocker with `--owner`:

```sh
agent-fleet block 7-release "a key for the test payments" --owner "Acme support" --until "they send it"
```

| `--owner` | The task says |
|---|---|
| an agent, by its id or short name, or a task | `Waits for <it>` |
| `human:<name>` or `operator` | `Waits for the operator` (on the board: `Waits for you`) |
| anything else, in your words | `Waits for <that>, outside the fleet`, with the time of the next look or `no next look set`, and `no agent works on it` when its owner does not work |
| none | `Waits, for whom is not said` |

A mistyped name of an agent therefore reads as outside the fleet. Of several waits the task says
one: the operator, else outside, else not said, else inside. `ps` lists the ones an agent holds;
queued ones are in `task ls`. The task's state and every ring stay
as they are.

## When an agent stops

The host classifies every stop and records it as `agent.stuck` with a cause. A question, a
full context, an empty quota, an error, an account problem, a permission prompt, a rate
limit, a wait on a shared resource, a deliberate hold, a plain wait or something unknown each
get their own action: a message to the lead, a handoff to the profile's `on_quota`, or a
`continue` once a rate limit lifts. Actions that touch an agent (the handoff, the `continue`)
run only under `host --stuck-act`; without it the host records the cause and tells the lead what
it would have done. An agent that never reached `working` after `handoff_min` minutes gets one
message to its lead. Nothing acts before the state has lasted `--stall-min` (an agy quota stop,
read from the program's own log, is the one exception), and each cause
acts at most once per episode. The table of
causes and actions is in [docs/PROTOCOL.md](PROTOCOL.md).

```
working ──▶ idle or blocked ──cause read from the screen──▶ agent.stuck ──lead answers──▶ working
   └──PR merged──▶ done ──▶ retire
```

(Simplified: `stuck` is a record on an idle or blocked agent, not a state of its own.)

![Agent states: working, idle or blocked, agent.stuck with its cause, back to working when the lead answers; done once the PR is merged, then retired](images/agent-states.gif)

A process that is alive but not progressing is reported `HUNG`; a process whose agent is gone
is `ORPHAN`. The messages carry the `agent-fleet kill` command that stops the process safely:
it refuses agents, panes, the fleet's own daemons and your own ancestors, and signals another
agent's process only when the watch reported it hung and a sample confirms it is idle. So an
agent cannot kill itself or a neighbour's work. A process a live `keep` covers is not reported
`HUNG`, and no hung report lets anyone but the keep's owner stop it.

## After the multiplexer's server ends

When the server of the multiplexer ends, the agents in it end with it. The host lists those that
were up and says in its log who of them can be resumed, and `agent-fleet doctor --comeback` says
the same before anything happens. By default it starts none of them. To have it start them:

```toml
# the machine's fleet.toml
[comeback]
start = true
```

herdr resumes sessions by itself too unless its own config says otherwise, and starts them without
the fleet's settings. Turn that off where the switch is on; `agent-fleet doctor` says when it is
not:

```toml
# herdr's config.toml
[session]
resume_agents_on_restore = false
```

A program you started yourself, outside the fleet, then does not come back by itself either.

It then resumes them one after the other, the coordinator first, then leads, then those with open
work they can go on with, in the folder and with the arguments they had. It waits while the machine is short of memory
or too loaded, and it does not start an agent whose session may still run somewhere. Those it
does not bring back are named to their leads, and on a card if no lead is up.

Only Claude Code is brought back today. A Codex is held and named like that: start a fresh one in its
place with `agent-fleet handoff <agent>`, which takes its issue, branch and worktree. When the
coordinator was a Codex, nobody takes the seat by itself. After 5 minutes a card says that there is no
coordinator. The command on it is `agent-fleet coordinator claude`; `agent-fleet coordinator codex`
works as well.

Before a rollback to a build older than the one that reads `[comeback]`, remove the section: an
older build refuses a fleet.toml with a key it does not know.

## Restarting agents after an update

Claude Code says "Update installed · /restart to apply". `agent-fleet restart <agent>` restarts
that agent and resumes its session: the host waits for its turn to end, sends `/exit`, and starts
the program again in the same pane with the arguments it ran with. The conversation, role, lead,
task and keeps stay. `agent-fleet restart --all` does this host's agents one at a time, without
the caller, lists the ones it skipped with the reason, and stops at the first that does not come
back. That agent's lead gets the command to recover it where the pane is at its shell; where a
program runs there, or that cannot be told, the message says to look at the pane first.

An agent is back when herdr names its session again. Codex may tell herdr only at its next turn, so
there its own resume and its empty prompt are enough after 10 seconds, and the answer says that the
session was read from the program's own arguments.

A Codex can be restarted only where herdr's own hook stands in its settings: without it herdr knows no
session, nothing is closed, and the answer is "no session id is known".

An agent in a pane herdr has no name for is named by its pane, as `w1:p1`, and herdr starts no
program under such a name. So it is not restarted (nothing is closed), a bare one is not put
right, and it does not come back by itself after a crash: its lead gets the commands to resume it
by hand. `agent-fleet doctor` names each one with the `agent-fleet rename` that mends it.

An agent starts with only its browser MCP servers. To give a running one another, put
`mcp = ["name"]` on its claude profile in fleet.toml (once every host runs a build that reads the
key) and restart the agent; new agents of the profile start with it. For one agent only, name it on
the command: `agent-fleet restart <agent> --mcp <name>`, or `agent-fleet spawn ... --mcp <name>`.

What a resume does not carry over: a mode or model changed inside the session (the restart uses
the start arguments), and scheduled tasks or monitors (claude asks before it stops them, and the
restart then leaves the agent as it was). If claude asks a question on resume, the restart
reports the agent as not come back.

An agent whose program runs an older version than the installed one is a `behind` finding. The
host also says, in its log and on that finding, whether it would restart it, or why not: the
installed version is under 4 hours old, the agent is not idle for an hour, its pane was typed into
within the hour or that cannot be told, `restart` itself refuses it (a draft, a background shell, a
dialog), or another goes first. **Nothing is restarted by this yet.** A scheduled task is seen
only when `/exit` is sent, so such an agent is said to be restarted and would then be left.

## Goals: project leads, links, order and proposals

The lead of a project stands above the leads of its goals. The coordinator names one with
`agent-fleet role <agent> --leads <project>`. That lead can check a proposed goal of the project
(`goal check`), except one it leads itself. The board shows the check. It opens nothing, and your
yes does not wait for it.

Agents write links: a goal and a task can carry up to 20, with `agent-fleet goal link <goal> <url>`
and `task link <task> <url>`; `--source` marks where the work came from, `--remove` takes one away.

### Ending a goal by telling the coordinator

Tell the coordinator clearly that a goal is reached, or to give it up: in its pane, from the board,
or in an answer on a card. It ends the goal with `agent-fleet goal end <goal> --reached|--given-up
--said "<your words>"`. The hub takes only whole sentences or lines that you wrote in the last 7
days, since the goal was made or last reopened; one word, such as "yes", is no order, and two words
count only when they are all you wrote at once. A question keeps its question mark. The goal's page and
the list of ended goals say who closed it and on which words; only you open it again, with **Reopen**.

The same for new words the coordinator proposed itself: tell it clearly to keep the words, after it
proposed the new ones, and it writes that with `agent-fleet goal answer <goal> --refused --said
"<your words>"`. It takes its own proposal back with `goal return <goal>`. Accepting new words, and
answering what a lead proposed, are still your press.

You can also dictate new words in the coordinator's pane and have it propose and accept them on that
line. The new words stand in it as whole sentences, each from the start of a line or after the end of
a sentence (not after a colon), and the line is newer than the goal's current words and than your
last no to new words. After you press **Ask me first**, only words you write later let the
coordinator skip the questions.

A few things about what counts as your words:

- A pressed option is the asker's wording. It proves nothing; a note typed behind it does.
- A short text pasted into the coordinator's pane looks like a line you typed: Claude Code marks only
  a paste of four lines or more, or of more than 800 characters. So a sentence that an agent wrote in
  the last 14 days, before you ever said it, does not count from the pane. Say it on the board then.
  **Any other short text pasted from elsewhere passes as yours.**
- The fleet notes what it types itself, and that never counts. If the note could not be written (a
  full disk) it counts for nothing until it is; if the program ended first, the line passes as yours.
- A line you typed in the coordinator's pane in an earlier turn cannot be quoted yet. Say it again.

### The order of projects

Projects have an order too; the coordinator writes it with `agent-fleet priority before <project>
[<other>]`. Tell it which comes first. What waits (the heavy queue, spawns, merges) goes by it,
after merge gates, reviewers and what has waited half an hour; nothing that runs is stopped.

### Proposals

An agent proposes work with `agent-fleet proposal add`, with what it gains and what it costs. A
lead or the coordinator takes it or turns it down, and says later what came of one it took
(`proposal end`). Accepting starts nothing. `agent-fleet proposal ls` shows what waits; `--all`
shows the rest too.

## Roles

| Level | Does | Does not |
|---|---|---|
| `root-coordinator` | Normally one per hub; the latest declared gets the escalations. Routes work, answers agents, merges at a reviewed sha, asks the human through the board | Write code |
| `domain-lead`, `implementation-lead` | Own a part of the work and the agents under it | |
| `implementer` | One issue: code, tests, PR; reports to its lead in one line | |

Each agent is also given a text for its role: the implementer's, the goal lead's (a domain or
implementation lead with a goal), the project lead's (the lead of a whole repository, declared as
a [standing lead](#standing-leads)) or the coordinator's. `agent-fleet rules --show <role>` prints
one. The fleet can also look through a repository and propose improvements. Nothing starts by
itself: ask the coordinator when you want it.

Set a level with `agent-fleet role` or `spawn --level`. A lead gets the messages about the
agents under it, and a message nobody reads goes up the chain to the root coordinator.

An implementer's question goes to its lead: `agent-fleet ask` from an implementer, and any `ASK`
tell to a lead or the coordinator, raise a question for its addressee, not a card. The addressee
answers it (`agent-fleet ask answer <id> "<text>"`) or passes it on to the operator in its own name
(`--passes <id>` on its card), and the operator's answer reaches both. With the lead gone it waits
on the coordinator, and with no coordinator either, on the operator. One left unanswered rings the
addressee again, then the coordinator (`host --waiting-min`), and that time runs from when they got
it, not while they work. A `BLOCKED` tell raises a blocker its recipient owns, as before. A question
that falls under a rule that is a lead's to decide (code design, the size of a pull request,
cleanup, starting agents, the test environment) is refused as a card: the lead decides it.

An agent that answers another agent's question can record by which row of the table of who decides
what it decided (`ask answer ... --rule <row> --why <sentence>`).

A lead that many agents report to is interrupted often. With `[tells] quiet_to_leads = true` in
`fleet.toml` (off unless you set it), a domain or implementation lead is not rung at once for an
agent's `INFO`, `FYI`, `NOTE` or `ACK`: all that wait ring once, 15 minutes after the oldest at
the latest. The board's Doorbells page then says so under "Undelivered". Set it on every machine,
the hub's too; version 0.1.10 and older refuse a file that
has it ([PROTOCOL](PROTOCOL.md#quiet-tells-to-a-lead)).

`agent-fleet ask log [--since 7d] [--json]` is the record of every question in the log: who asked,
the rule, the advice, the answer, the operator's tick or send-back and the time to answer, sums per rule and
asker, and the `ASK` and `QUESTION` tells between agents (their reply is paired by `ref`, a
guess). `--guesses <file>` counts judgements of old questions beside the ticks, never as ticks;
the command judges nothing itself (#1741). Since #2881, which took the tick away, an answer says
only that it was sent back ("avoidable"), or nothing: the "needed" count is of earlier answers and
grows no more, and the "avoidable" of earlier answers includes every tick nobody touched.

### Standing leads

A repository's lead is declared, not remembered by a coordinator session (#1265). In the
fleet.toml of the machine the lead runs on:

```toml
[leads."<owner/repo>"]
name = "<agent name>"
profile = "<profile>"
host = "<this machine's host name>"
brief = "~/<path of the lead's brief>"
```

That host declares it to the hub each minute. The hub keeps what each lead is now: who holds it
(after a handoff or a rename, the new agent), its last starts, and whether it is up, starting,
handing over, being retired, missing or stopped. When the lead has been missing for 2 minutes, its
host starts it again, at most once in 10 minutes, and not while the host is over its limits or out
of quota; the root coordinator hears each cause once. A lead that is missing again after 3 starts
in an hour or 6 in a day is stopped: the root coordinator is told, `agent-fleet doctor` shows a
`lead` finding, and nothing starts it until it comes up by hand or its `[leads]` entry changes.
`retire --replace-lead` stops it the same way once the retire has removed the agent.

The host never starts a lead while another domain lead of the repository is up: it tells the root.
If the repository already has a lead when you add the entry, give that agent's name. Change the name while
the lead runs, and that agent keeps the lead until it goes down for good or is retired; then the
new name is started, not the old one. An entry removed from the file is withdrawn after 5 minutes.
Two hosts declaring the same repository: the first keeps it until it has been silent for a day,
the second starts none and says so. Add the table only once the host runs a build that knows it:
an older one refuses the whole fleet.toml.

### Agents at rest beside free work

The fleet itself notices that agents stand idle while work has nobody. No agent, session or
setting is needed for it, and it starts nobody: it says what it sees and a lead decides.

**To the lead.** When nobody has worked under a lead for 15 minutes, at least one of its
implementers could take more, the lead has started nothing for an hour, a machine has room and
there is work, the lead is told once: who rests since when, which of them have a full context (then
the next piece goes to a fresh agent), up to three pieces of work, the room on the machines and what
the quota carries. If it starts nothing in the next 30 minutes the coordinator hears it too. The
lead is told again only after it has started something, and not within 4 hours. To start something
is to start an agent or to give a task; a handoff is neither, and work given by a bare tell is not
seen.

**To the coordinator.** When three or more implementers, over all leads, could take more and have
stood for an hour, the coordinator gets one line with all of them, at most every 4 hours. It covers
what the first ring leaves alone: a lead with one agent at work and others at rest.

**An agent that could go.** When an implementer has rested for 12 hours, its pull request is open and
its READY has its yes, its lead is told once for that pull request: the agent may go, or what is
still missing for that, or why the cleanup was refused. An agent held on purpose is named with what
holds it; then there is nothing to do. This line comes also with no room and with the quota spent,
since an agent that goes frees memory. It lets nobody go: the lead does, with `agent-fleet retire`.
Nothing is said while somebody still has to act on the pull request: no verdict yet, or `CHANGES`.

`IDLE`, `HELD` and `WAKE` stay as they are.

**Who could take more.** An implementer that nothing keeps: no limit of its account, no open
question, blocker, dependency or declared wait, no background job of its own in the last hour, no
`CHANGES` to answer (as a verdict, or as a tell after its READY), no READY that waits for a verdict, nothing its lead told it in the last 30
minutes, and no open task without a READY. Waiting for the merge keeps nobody.

**Which work.** Tasks nobody holds, in [the order of goals and tasks](PROTOCOL.md#the-one-order).
Then open issues of the connected repositories on GitHub that are no task yet, are assigned to
nobody, that no open pull request names (`Closes`, `Fixes`, `Refs`) and that somebody touched within
14 days: what matches the lead's areas first, then the newest, which the ring marks `by date alone`.
Only repositories in which a lead had an agent's worktree within 7 days count.

On a public repository anybody may open an issue, so a ring and `doctor` name one by its number
and never by its title: not the title, and not which of its words fit a lead (`it fits what this
lead works on`). A task of an issue is named by its number too, and so is one with a link.

**To keep a piece from being named**, park it: `agent-fleet task add <task> --queued`, then
`agent-fleet block <task> "<why>" --until "<when>"`. A word in a tell is not read.

**Quota.** The host notes how fast each account is used. When the rest does not last until the reset
the ring still comes and says so: no new agent now, and a free one takes the next piece only in
place of other work. From 90% used it is silent, unless another account has room, which it then
names. What is not known is said as not known.

**On the board.** The Agents page says in each row why an agent at rest rests: what it waits for,
that it is free, that it is finished (its context is full, or its work is over), or that no reason is
known: it holds a task and nothing explains its rest. A lead with nothing to wait for stays `idle`.
The line on top counts every agent once and says how many tasks nobody has, open issues among them.
It opens to who is free, the next pieces of work and, when the quota stops a new agent, until when it
lasts. The issues, the quota's pace and the room are files of the coordinator's host, so the board has
them only when the hub runs on that machine and the host's pass is under 30 minutes old. Without them
only tasks are counted and the line ends in `(issues not read)`.

`agent-fleet doctor` shows the same as `idle-work`, a repository whose issues could not be read as
`issues-unread`, and as `free-lead` a lead that has been free for 30 minutes while a task in its
repositories has nobody. A task nobody has moved for 14 days is offered to nobody: `doctor` counts
those as `old-tasks`, to give or close.

### Work that did not reach its end

A task can end while a part of its issue is not done, and nobody notices. The coordinator's host looks
for that once a minute and tells the lead a day later, by number:

- the task ended, its issue is open, and `task done` was given no word of what is left;
- it ended with `--all`, and no merged pull request about its issue is known, or the issue is still open;
- it ended with a rest, and no task has that rest;
- a pull request has been READY for 12 hours and is not merged. The line says what its task waits for,
  in the task's words, or that nothing is on record.

It is silent while an open task, pull request or question to you has the work. The lead answers with
one command: `agent-fleet task done <task>` with `--all`, `--no-code "<why>"`, `--rest "<what>" --due
<time>` or `--given-up "<why>"`. For a pull request that waits on purpose, say so on its task:
`agent-fleet block <task> "<what it waits for>"`.

Each piece is said once to the lead and, if it still stands a day later, once to the coordinator. A
lead gets at most one such message a day. `agent-fleet doctor` shows the list as `work-path`.

The look ends at main. Work that is merged and in no release, or released and not yet on a machine,
is not named. For now it covers agent-fleet's own repository only.

## Glossary

| Term | Meaning |
|---|---|
| hub | The one process that keeps the event log and the folded state |
| host | The watcher on one machine and herdr session; it feeds events to the hub and keeps a replica |
| pane | A herdr terminal pane; one agent lives in each |
| worktree | A git working copy in its own directory, so agents do not collide |
| brief | The start instruction typed into an agent: the project's rules, its task, how to report |
| role text | What the program says to a role, after the brief; your `rules.md` and the repository's follow it |
| project lead | The standing lead of one repository: its goals, the order of its work, its open pull requests |
| goal lead | A lead that carries one goal to its end: cuts it into tasks and starts implementers |
| doorbell | A message typed into the recipient's prompt, then confirmed with `msg.delivered` |
| VERDICT | A `review.verdict` event for the PR (`agent-fleet verdict`), `ready` at the head's full sha; the `VERDICT:` comment it posts is the trail only — the gate reads the event, and prints its writer |
| gate | A check that must pass before `merge` |
| retire | Closing an agent and removing its worktree; uncommitted work is saved as a patch first, or keeps the tree |

## Commands

From `agent-fleet --help`; every command has its own `--help`.

| Command | What |
|---|---|
| `hub` | Run the hub: the log, the fold and the sequencer, over HTTP + SSE |
| `peer` | The links to other hubs, for tells between them. An operator's command: an agent is refused |
| `mint-token` | Mint a token that may post only as `host:<name>` (and its agents) or `agent:<name>` (the agents on that host), into the hub's token table; or `panes:<name>`, which posts nothing and only lets that host show its panes; or `peer:<name>`, which only lets another hub dial this one to tell (`peer add` there). Run it where the hub runs |
| `panes` | Whether the board on the hub may show the panes of this machine's coordinator and leads, read only: `on <token file>` or `off`. Run it on the machine whose panes they are |
| `host` | Run the host agent for one herdr session: presence, machine load/memory/disk, replica, doorbell delivery, and spawn requests for this host |
| `host-install` | Linux, as root, once per host: keep the host's token where its agents cannot read it (see Sealed host token) |
| `gate` | Report a release gate run to the hub: `started` (prints the run id), one `lane` per lane, `finished` with the verdict. A red `finished` also opens one unowned root-cause task for the run, which the fleet ends once the same gate is green at that commit or a newer one, unless an agent has taken it |
| `api` | Protocol metadata |
| `ps` | What every agent is doing, with the memory (RSS) and CPU of its whole process tree as its host last sampled it, a PARKED column for an agent held on a blocker or queued for a resource, and a SEATS table of busy, parked and idle agents per profile and repository |
| `found` | The agents that run already and the fleet does not know: T3 Code's chats and the programs the hosts' scan sees. It only reads, and prints no text of a chat |
| `top` | What each agent's process tree holds on this machine, by kind: the agent CLI, MCP servers by name, browsers, dev servers, tests, builds; processes no agent owns come last. The host line shows free disk; an agent with cached disk use (its worktree or an attributed cache) shows it and its share of the disk |
| `peek` | Print what is on an agent's screen, without opening its window. It only reads, and for an agent of this machine only |
| `room` | How many more agents each host has room for, heavy and light, from its last health report and what its agents held in the last day; the line names what gave none. It changes nothing |
| `release` | What the next release would be: the newest commit of `origin/main` whose checks all passed, its number and its notes. Run in a whole clone; `gh` answers for the checks. It changes nothing |
| `self-update` | Every host that is up pulls `main` in the clone its binary was built from, rebuilds and restarts when the pulled commits change the binary, and prints the commit each one then runs. A dirty clone or one not on `main` refuses. A host with a merge under way is skipped, and named |
| `sweep` | Every host that is up (or only `--host`) runs its disk sweep now, with the same proofs as its own, past its timers and pressure triggers (stale target caches go even with room; Docker prune and repo cleans keep their gates), and prints its report: the space freed on each filesystem, what it removed, and what it kept and why |
| `instances` | The agent-fleet instances on this machine and the hub each one uses |
| `init` | Write this machine's fleet.toml, brief.md, coordinator.md and rules.md (yours, for your own rules) into the instance's config dir (`AGENT_FLEET_CONFIG_DIR` overrides it): commented templates with a profile for each agent program on PATH and one default rule. Never overwrites an existing file. Lists the user-level Claude and Codex skills that drive terminals (herdr, tmux, cmux) |
| `setup` | From the installed program to a working board: writes the settings, starts the hub and the host in panes, connects a repository, starts the coordinator and opens the board. Does only what is not done yet, so run it again after a restart. Never installs or signs in; without a terminal it asks nothing. `--guide` prints the steps for the agent that does this for a person; `--check` only looks; `--remove` takes away what it started |
| `coordinator` | Print the coordinator prompt for this machine's hub: the generic coordinator agent (`coordinator.md` in the config dir, written by `init`), then your `rules.md`, then each connected repository with the project rules to read for it. With `claude`, `codex`, `omp` or `cursor`, start that program in this terminal with the prompt loaded; its first message has it take the root-coordinator role. Only `claude` and `codex` support `--pane`, only `claude` `rotate`. `tick` snapshots host pressure, quota, PRs and probes and wakes the coordinator only on change |
| `rules` | The rules of this fleet's agents: which copies in the settings folder were edited. `--show` prints the finished text a role starts with. Only `--take` and `--undo` change anything, for a person or the coordinator |
| `repo` | Connect a repository to the fleet on this machine: `add` records its checkout in the machine's fleet.toml, `ls` lists, `rules` shows what reading fleet.toml per key changes, `rm` disconnects. The host picks changes up without a restart |
| `dev` | Per-worktree dev environments from the repository's `.agent-fleet/dev.toml` (`up`, `down`, `status` …: each worktree gets a slot with its own ports and values, runs its own services, and shares the infra; `db`, `test`), the worktrees of the connected repositories (`ls`, `clean`), and the agents and PRs on them (`agents`, `prs`) |
| `tui` | The fleet on one screen, live: agents, hosts, worktrees, tasks, findings, resources, asks; `:` runs any command from it. `--all`: every instance on this machine |
| `task` | Tasks: `add` claims (exclusive), `done` finishes, `rm` cancels or releases, `rename` changes the slug or title |
| `goal` | Goals: what should be true in the end. A name is `x` or `goal:x` (a-z, 0-9, -) |
| `goals` | The goals that are not closed: words, version, lead, state, what they wait for |
| `pr` | Open a pull request, or comment on one, on a OneDev server. On GitHub use `gh` |
| `dep` | Dependencies between tasks: <task> is blocked by <on> |
| `block` | Raise a blocker on a task. Prints the blocker id |
| `kill` | Signal processes safely: TERM, then KILL after --grace. Refuses agents, panes, the fleet's daemons and anything above them, your own ancestors and other agents' processes; kills only your own processes, orphans `doctor` proved, and processes the watch reported hung that a 5 s sample finds idle and no other agent's keep covers — a provable test daemon (a hub/host whose instance and data dir no registered instance owns, the dir under a temp root or your tree) counts as your own like anything else; so does a hub whose --db and --token-file are in your session's scratchpad and that no agent talks to. Your own includes what your pane started after you did, wherever it runs (its environment carries your pane), and an `agent-fleet` command there other than `hub`/`host` is no daemon. An agent program on a tmux server of your own (socket and its working directory in your scratch, the server started by you, nobody attached, no fleet agent's conversation) is your trial and may be ended; one whose conversation cannot be told is refused. Look first which conversation runs in its pane; only when it is none of the fleet's, and only as the one who started that tmux server: `tmux -S <full path of its socket> kill-server`, never without `-S`; otherwise ask your lead. A multiplexer server (tmux, screen and their like) is spared, and so is what runs in one without your mark: only a test server of your own, its socket in your scratch and nobody attached, may be ended. A refusal kills nothing and is logged |
| `keep` | Declare a process on this host intentional: it — and each descendant of it, whatever the descendant's working directory — gets no ORPHAN verdict or kill suggestion while the keep holds — until `--until` passes, the process exits, the owning agent retires, or, with no `--until` set, the owner stays down past a restart's length. Only the agent whose assigned worktree it runs in, or its lead, may keep it. A process no worktree owns is kept for `--for` — default: the caller — and only the named agent itself, a domain-lead or the root-coordinator may write that keep. The keeper may be an agent of another host (a job it started here over ssh), given a token here that may post as it. `proc`, `ps` and `doctor` show it kept, with `--why` |
| `hand-over` | Hand a folder of your own scratch to the fleet: this computer's host removes it, build output you are done with. It goes only when the folder is inside the scratch of the agent whose pane you run in (its folder of the fleet's, or the scratchpad of the Claude session that runs there), is a cargo target or Xcode derived data by what is in it, holds no git repository and no file of a secret's name, and no process has it open or works in it. Otherwise it stays, and the answer says why |
| `run` | Run a command detached, in its own process group, recorded as this agent's job: the `AGENT_FLEET_JOB` env marker plus a `proc.detached` record (the leader's pid is the group id; its start time pins the record against pid reuse) attribute it and its whole subtree to you however it reparents — never an orphan, `ps` lists it, the watch covers it, and your retire stops the group. For long jobs — dev stacks, release gates — that must outlive the shell that started them. Output goes to <data dir>/run/<pid>.log. With `--heavy` and no `--detach` the command waits on the machine's heavy-job queue, then runs in the foreground with inherited stdio and its exit code |
| `hook` | Hooks for agent harnesses |
| `resource` | Capacity rules for the resources hosts report |
| `unblock` | Resolve a blocker by its id |
| `wait` | Declare this agent's own wait, with no task (`wait <reason> [--until <text>]`, `wait --clear`): ps shows it held and its lead is rung HELD, not IDLE |
| `hand-in` | From a chat outside the fleet: give the coordinator a task, in the person's own words (#2192). Prints its id and how to hear of it with `follow` |
| `follow` | Wait for the next news of a task handed in with `hand-in`: a question, or the report. Ends by itself after 110 minutes without any, and prints the command that waits on |
| `ask` | Raise a question (`ask <task> <question>`); answered elsewhere? `ask withdraw <id>` it |
| `dismiss-red` | Drop the notice of a red workflow by hand: for the run it named and every older one. For the coordinator and the repository's leads. A newer failure is told again |
| `decisions` | Search what was decided: answered cards, what was written down from a chat, notes. Every word has to match; only what still holds is shown. Look here before you ask |
| `said` | What was typed in agents' panes and answered, kept with passwords and tokens masked: list it or forget it. An agent sees and forgets only its own pane's; a person at a terminal of their own, all |
| `role` | Declare an agent's level of responsibility (root-coordinator, domain-lead, implementation-lead, implementer), or with no level show its role, its chain of leads and its direct reports |
| `spawn` | Spawn an agent on an issue, or with `--title` on work that has none: the machine's fleet.toml (`agent-fleet init`), or the project's own `.agent-fleet/fleet.toml`, picks the profile and host, the host agent runs it (worktree, env scrub, agent start, the brief) and answers `spawn.result`. Follows the hub until the result arrives (10 min). A refusal for the host's load or disk is queued, not lost: this host starts it once the limits allow. `--reviews <owner/repo>#<pr>` starts that PR's reviewer and names it, by a lead or the root only. `--role` and `--estimate` pick the model where `[classes]` is set |
| `unqueue` | Take a queued spawn out of the queue (`agent-fleet ps` lists them): only its requester |
| `handoff` | Hand an agent's issue, branch and existing worktree to a new agent of `--to` (default: its profile's fallback; a domain lead whose profile has none keeps its own), then close the replaced agent's pane and workspace, not while its prompt line holds unsent text. `--dry-run` only says what it would do |
| `retire` | Close an agent and retire its worktree, locked: unsaved changes are saved as a patch first. A change no patch can hold, a new or changed secret, or an ignored note of its own in a tree with changes, stops the retire and is named to you and the agent's lead; `--decide` then says stash (takes the tree, secrets too) or keep, or delete, which is a person's alone. The answer names the ignored env files, keys, notes and pictures that went and are not as in the main checkout. fleet.toml's `retire` hook removes the tree, else `git worktree remove` (ignored files such as `target/` go with it). Run it on any host: it asks the agent's host through the hub, so the request and the host's result are in the log. An agent whose spawn record is gone still retires: the pane closes and it is down, and the answer names the tree it left and why. `--worktree <path>` instead retires a linked worktree by path, on this host — one a spawn's record, the marker spawn left in its git dir, or a `worktree.state` record headed at a sha a fleet PR ended on proves the fleet made. A live pane the hub has no agent for must be closed by hand first. A domain-lead or root-coordinator is a standing lead and is refused unless `--replace-lead <reason>` replaces it. `--pane-only` instead closes only the pane of an agent a handoff replaced — the leftover the handoff could not close; the worktree is the replacement's. For an agent on another host the retire is queued and the command returns at once: read the answer with `--result <event id>` (an agent that asked is also sent it). An agent needs the person's yes: `ask retire <agent>`, then `--card <id>`. Its lead needs none for an agent that the cleanup would take as it is |
| `restart` | Restart an agent's program (to apply an update) and resume the same session in the same pane, with the arguments it ran with; the pane's shell keeps its environment. The agent's host does it, once the agent's turn has ended (it waits 10 min at most, and never interrupts). Refused, with the reason, over an unsent draft, a missing directory, no known session, a running background shell or a program other than claude and codex, on herdr only. An agent that does not come back: its lead gets the command that recovers it. The agent itself, its lead chain, the root coordinator or a person at a shell may. Restarting yourself returns at once and happens when your turn ends |
| `worktree` | Say whose a worktree is, when the fleet has no record of it (`claim`) |
| `adopt` | Re-register a live herdr pane as the named agent the hub lost (its name was dropped when it restarted in the pane). Run in a herdr pane of the same session. Refuses a pane another agent holds and a name already up in another pane. For an agent that is up and has no spawn record: `take-in`. `doctor` lists herdr agents the hub does not know (`unknown-pane`) with the command to run |
| `take-in` | Give an agent somebody started by hand the record a spawn would have left, so that it can hand itself over like any other: `agent-fleet take-in <name> --profile <profile>`, with `--lead` when its role names none. Its lead, a lead above it, the coordinator or a person runs it, never the agent itself, on the agent's machine, and so agrees that a later handover closes its pane. It prints how the agent was started and how the profile starts its successor; where that one may ask a person less, by its arguments or its environment, only a person takes it in. The fleet still never closes it by itself, and leaves its pane open at the handover over a draft that was not sent; a retire of its successor is refused while that pane holds one |
| `claim-tree` | Claim a worktree you made on another host (over ssh) as yours: `retire` names it in its answer, and removes nothing on the claim. Only an agent may claim, for itself |
| `rename` | Rename a live agent in the hub and in herdr together: `ps`, doorbells and `tell` use the new name, the old one still reaches it, and its task, roles, keeps and PR stay with it. Its worktree and branch keep their names. The agent itself, its lead chain, its own domain's lead or the root coordinator may; a name already up or still named by a record, one herdr refuses, or an agent on a host too old to follow renames is refused. A name only earlier sessions of the same job left is taken over with its records. So is one only this same session's own tells name, from a time its herdr pane alone was called so |
| `verdict` | Give a PR's verdict: `agent-fleet verdict <owner/repo>#<pr> READY|CHANGES <full sha>` writes `review.verdict` — the verdict evidence `merge` reads — and, only when the fold keeps it, posts the `VERDICT:` comment as the human-readable trail. The fold counts it from the PR's host-spawned reviewer, a lead or root when a `READY` tell names the PR's author, the reviewer `agent-fleet reviewer` named, or the legacy `reviewer` profile a lead or root spawned for that PR and sha; the author's own is refused, naming its writer (the implementer's or, when no worker announced the PR, that of the lead that did), while a CHANGES is a veto anyone may write. In a herdr pane the writer is the pane's agent; a `--as` that disagrees is refused |
| `reviewer` | Name the reviewer of a PR: `agent-fleet reviewer <owner/repo>#<pr> <agent>` writes `review.named`. A lead or the root only, never the PR's author or yourself. It holds for every later head of the PR until it ends: that agent's `review-posted` settles the review owed and its verdict counts. A later naming replaces it. Run it only once the hub runs a build that knows the event: an older hub refuses it |
| `review-posted` | Record the independent reviewer's posted review: `agent-fleet review-posted <owner/repo>#<pr> <full sha> <findings>` writes `review.posted`, the durable review evidence `merge` reads. The PR comment is the human-readable trail; only the reviewer the PR lifecycle names for that sha, or the one `agent-fleet reviewer` named, counts. The hub does not authenticate the writer per agent, so in a herdr pane the command pins the pane's agent and refuses a disagreeing `--as` |
| `merge` | Merge an approved PR (or, with `--batch`, several checked together): only when the PR lifecycle keeps a `review.verdict` `ready` at the head sha (a READY at an ancestor sha carries across clean merges of the base), its head is still `sha`, a due independent reviewer has written `review.posted` and everybody else asked to review that sha has answered or had 30 minutes, which the merge waits for (unless `--skip-review <reason>` overrides), no submodule pin moves backwards, and the repository's gate (`[merge] gate` in the base branch's fleet.toml) and its required checks pass (a required check cancelled before any step of its job ran is re-run once per merge), and, with `[merge] up_to_date = true` (default false; set it only once every host runs a binary that knows the key, as an older one refuses the table), the base has not moved past the head (update the branch, let its checks run again); then `gh pr merge --squash --match-head-commit`, never `--admin`. Each `[merge]` key the base branch's `.agent-fleet/fleet.toml` leaves out, or all of them with no such file, comes from the merging host's machine fleet.toml (e.g. `gate = "scripts/merge-gate.sh"`, which builds and tests the PR head merged locally into the base tip, #1051, #1084); `[merge.repos."owner/repo"]` there goes over both for one repository, #1062, except where it would loosen the merge ([per key](PROTOCOL.md#fleettoml-per-key)). `[merge] host` names the host it runs on, asked through the hub. `merge --batch <owner/repo>` stacks the approved PRs, checks the stack once and merges each the check covers; a broken one is found by halving and its implementer told ([protocol](PROTOCOL.md#batches)) |
| `tell` | Ring an agent's doorbell: `[fleet <from>→<to>] TYPE ref: text (ack <id>)`. A `READY` must name its pull request as `<owner/repo>#<pr>`, in the reference or in the text, and the PR's head sha in the text; else it is refused. One that does not move the PR, because another agent is its implementer, is sent with a note on stderr of what is missing |
| `broadcast` | Tell an audience: exactly one of `--all`, `--repo`, `--holders` (with `--host` to narrow it), `--host` or `--leads`. Only the root coordinator and domain leads send it; from any other agent it goes to its lead as one `ASK` carrying the audience, type and text. |
| `read` | Read your own tells: every one sent to you (or to a role you hold) not read yet, delivered or not, oldest first with its original sender and time; each is then acked (`msg.read`), so it stops being rung again. Run it at every turn start, and never cut its output: what you cut away counts as read |
| `sent` | Your tells and where each is: `sent` (waiting for a ring), `unread <age>` (delivered, not read yet), `read`, `dead-lettered` or `dropped`. One to an agent of another hub is `sent`, `delivered`, `read`, `answered` or `failed` |
| `digest` | Slow work now: per lead the five open tasks furthest past their expected time, the blocked chains and the open asks, and a line for each lead over its limits. The root gets the same text once a day as `DIGEST` |
| `leads [--repo <owner/repo>] [--for <issue or words>]` | Each lead that is up: free, busy or overloaded, with its reports, what waits for it and how long, the agent-hours they waited in 4 h and its median answer time; and which lead is not needed. `--for` names the lead whose declared domain, or whose trees and tasks, match the issue (`owner/repo#12`, or `12` with `--repo`) or the words. A lead is overloaded with 10 reports or more and over 3 agent-hours waited, or 3 waiting and the oldest over 30 min, for 30 min; `[lead_limits."owner/repo"]` in the machine's `fleet.toml` (`reports`, `waited_hours`, `oldest_min`, `hold_min`) changes that, only once every host of the fleet knows the table. It starts nobody. When a lead is overloaded, the coordinator's host tells the coordinator and that lead (`ADVICE`): a second lead is worth it, with the lead's open tasks by the hours they waited; or hold new starts, because a free lead matches the work or no host has room; for the root coordinator only what waits. Each of these is told once, until the lead has been inside its limits for 6 h |
| `assess <owner/repo#12>`, `assess --title <words> --repo <owner/repo>`, `assess --score`, `assess --correct <task> --kind <kind>` | How long a task may take, by rules from the record: the usual time and the time three in four stayed within, first of every finished task of the repository, then of the tasks whose titles are alike, with their numbers; with fewer than three alike, `no history for this`. Then the kind the title says, only where a rule that was sure enough in its measure matched (`fix` and `text or look`, about 3 in 4; `research`, 1 in 2), else `not clear from the title`; a fix also gets the usual time of fixes. A title that names a secret, a permission, a deletion or a migration is said to need a second look. `--score --truth <file>` sets the kinds against a sorted sample (`<task id> <kind>` a line). A task's time runs from its assignment to the merge of its pull request, else to its completion. `--score` says how far these guesses were off over the newest third of the finished tasks, each judged only by what had ended before it began, beside the median of all tasks and `--expect`. It only advises. `spawn` shows it in two lines, with the usual time as a proposed `--expect` where none was given, waits for it no longer than a second, and keeps it, with `--kind <fix\|feature\|text-look\|research\|data\|operation>` when given; `--correct <task> --kind <kind>` gives a task its kind later, the last one counting. `--score` takes a kept advice as it was given, and sets the given kinds against the rules. `--db <hub.db>` reads a log file instead of asking the hub. |
| `stats` | Scorecard per routing profile (or agent program, or `--by agent` with the memory and CPU each agent's tree held): speed, quality and predictability, computed from the events the hub already logs. `--log` prints the fleet's own vitals instead: doorbell latency and loss, event lag, host and hub load. `--flow` prints per project the READY→merged lead time (7 days), the PRs waiting for a review and the idle seat-hours today. `--per-pr` prints the tells and tokens per merged pull request, day by day. `--disk` prints the space the fleet cleared: total, since when, by day, removed worktrees and sweeps, the number of cleanups and the averages. What was recorded before files shared with a package cache were left out counts shared files too, so the real number is lower; `--disk` and the board's card say how much of the total that is |
| `proc` | What the log says of a process on this host: `hung`, `kept` (an agent declared it intentional), `orphan`, `waiting` (in a lock's queue), `no report` (not hung, or not watched), or `gone` |
| `doctor` | What needs a look, printed with what was not checked first, then each finding that may need an act, and large kinds (duplicate pairs, temp folders, waiting orphan PRs, holds) as one line with a count; `--json` has every finding: stale, hung or heavy agents, duplicate work, forgotten worktrees, unpushed commits, runaway process groups no agent or gate owns; `temp` lists temp-root folders (stray worktrees) over 500 MB (`[doctor] temp_min_mb`) with size, proven owner and whether it is up, report only; `heavy` is 4 GB or 200% CPU unless the machine's `[doctor] heavy_rss_gb` / `heavy_cpu_pct` say otherwise; a host past `[doctor] swap_used_gb` of swap (off unless set) is a `swap` finding (set `[doctor]` only after the hub and every host run a build that knows it: an older build refuses the machine file) |
| `migrate` | One-shot: end every open task the record already decided, and count what stays. A dry run until `--apply`; for the root coordinator |
| `bench` | Load-test a throwaway in-process hub: post latency, throughput, follower lag, 409 races |
| `priority` | The one order the queues go by: the open tasks of goals, the first first, and what waits now. Changed with `goal before` and `task before` |
| `state` | The folded state |
| `ui` | The board in the browser (live, every status), or with --text here. Over ssh: the line that opens it on your own computer |
| `pair` | Pair a phone with this hub: prints a QR code and a link, good for 10 minutes and one phone. Only in a terminal of your own |
| `devices` | The phones paired with this hub and when each was last seen |

## Security

The hub needs a bearer token for every request, binds a specific address, and has no TLS.
Agents run as the same Unix user as their host and can read its token. `agent-fleet kill` refuses
other agents' processes and checks every hung report against the live process before it signals.
An agent can also read an `env_file` key, and print it: protect yourself with a key made for the
fleet, with a spending cap at the provider, never your main key.
A paired phone ([A phone](#a-phone)) is as good as a shell; the port for phones is closed unless
you open it.
[SECURITY.md](../SECURITY.md) has the trust model and how to report a vulnerability.

## More

- [docs/PROTOCOL.md](PROTOCOL.md): the spec. Events, the rules the hub enforces, the HTTP
  API, doorbells, presence, spawning, self-update, killing processes.
- [docs/](README.md): the other documents.
- [CONTRIBUTING.md](../CONTRIBUTING.md): build, test, the code map and the conventions.

MIT licensed. See [LICENSE](../LICENSE).
