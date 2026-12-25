# Start with the fleet

You use one AI coding program, or several. Here that program sets up agent-fleet for you. Does a
fleet already run? Read [Use a fleet that already runs](USE.md).

## 1. Copy this

Put your repository in place of `OWNER/NAME` and paste the text into your program: Claude Code,
Codex, Cursor or any other that can run commands on your machine.

```text
Set up agent-fleet for me on this machine, for my GitHub repository OWNER/NAME.
Read https://raw.githubusercontent.com/kirmalyshev/agent-fleet/main/docs/START.md
and do the part "Steps for the agent", in order. Ask me first where it says to ask.
At the end, tell me how to open the board.
```

Stay near it: it needs your yes on the way, to run commands, to install what is missing, to sign in,
and to trust your repository's folder. When it is done, open the board and tell the coordinator
what you want. [Your first day](FIRST-DAY.md) shows what to say.

**Using Codex?** Its sandbox holds back the network and most folders. In an ordinary `codex` window
it asks you each time. `codex exec` never asks, so there it cannot even read this page. If you do not
want to be asked each time, start it like this. It is your choice, because it lets Codex use the
network and write in the folders named here. Nobody has tried it to the end yet.

```sh
mkdir -p ~/fleet ~/.cargo ~/.config/agent-fleet ~/.config/herdr ~/.local/share/agent-fleet
cd ~/fleet
codex --sandbox workspace-write -c sandbox_workspace_write.network_access=true \
  --add-dir ~/.cargo --add-dir ~/.config/agent-fleet --add-dir ~/.config/herdr \
  --add-dir ~/.local/share/agent-fleet
```

- The network is for the download, the build and the hub's own address.
- With Homebrew there is no build and no copy of the source, but `brew` writes into its own folder:
  Codex asks you then.
- `~/fleet`, where you start it, takes the copy of agent-fleet's source.
- `~/.cargo` is for the build. This includes the programs in `~/.cargo/bin`, so Codex can change
  those too.
- The others hold the fleet's settings, herdr's settings and the fleet's log. On a Mac the fleet
  keeps its settings and its log in `~/Library/Application Support/agent-fleet`: name that folder,
  in quotes, in both lines instead of `~/.config/agent-fleet` and `~/.local/share/agent-fleet`.

**Workers run without asking.** Nobody sits in front of a worker, so most profiles that `init`
writes let it run commands without a permission prompt. Read `fleet.toml` before you give the fleet real
work, and change the `args` if you do not want that.

You need a Mac or a Linux machine that stays on while the agents work, and a GitHub account.

**A second machine?** When the fleet runs and you want agents on one more machine, paste this
into a program on the **new** machine. Put in your repository, and how you reach the machine where
the hub runs:

```text
Add this machine to my fleet, for my GitHub repository OWNER/NAME.
The hub runs on another machine, which I reach with ssh as USER@HOST.
Read https://raw.githubusercontent.com/kirmalyshev/agent-fleet/main/docs/START.md
and do the part "Steps for the agent: a second machine", in order. Ask me first where it says to ask.
At the end, tell me what still waits for me.
```

It needs your yes to install, to restart the hub once and to make services, and you sign in to the
agent program there yourself.

## 2. What works with your program

"Not tried" means that nobody has tried it yet, not that it fails. The name in brackets is the one
`fleet.toml` and the commands use.

| Program | Installs the fleet for you | The fleet starts it as a worker | Can be the coordinator | Hooks and kill guard | Usage limits seen |
|---|---|---|---|---|---|
| Claude Code (`claude`) | yes | yes | yes | yes, the fleet sets them | yes |
| Codex (`codex`) | not tried to the end | yes | by `spawn`, not tried | no | yes |
| Devin (`devin`) | not tried | yes | by `spawn`, not tried | yes, after you [add them](GUIDE.md#wire-the-agents) | yes |
| Antigravity (`agy`) | not tried | yes | by `spawn`, not tried | no | yes |
| Oh My Pi (`omp`) | not tried | yes by the code, not tried | yes by the code, not tried | no | no |
| Cursor (`cursor`) | not tried | yes by the code, no full live run | yes by the code, no full live run | not seen to work | no |
| Grok Build (`grok`) | not tried | yes by the code, not yet with a real model | no | yes, the fleet sets them | yes, once reached |
| Gemini CLI | not tried | no | no | no | no |
| Copilot | not tried | no | no | no | no |
| OpenCode | not tried | no | no | no | no |
| Amp | not tried | no | no | no | no |
| Any other | not tried | no | no | no | no |

- **Worker**: an agent that the fleet starts on a task. On [tmux](GUIDE.md#run-on-tmux) the fleet
  starts only `claude`, `codex`, `devin` and `agy`, on [T3 Code](GUIDE.md#run-on-t3-code) only
  `claude` and `codex`.
- **Coordinator**: the agent you talk to. Only `claude` can hand the role to a fresh session when
  its context is full.
- **Kill guard**: a hook that stops an agent from killing processes that are not its own. Without
  it, only the agent's instructions say so.
- **Usage limits**: the fleet sees that the program's account is used up and can move the work.
- **Cursor and Grok Build**: the `cursor` profile starts `cursor-agent`. Cursor renamed that
  program to Grok Build, and an update puts Grok Build in its place. A `cursor` spawn then
  refuses: use the `grok` profile. See [Cursor agents](GUIDE.md#cursor-agents) and
  [Grok Build agents](GUIDE.md#grok-build-agents).

Your program has a "no" under worker? Read [Any other program](#any-other-program).

## 3. Your case

- **Everything on one laptop.** Use the text above as it is. Agents stop while the laptop sleeps.
- **A server, and an editor on your laptop.** Paste the text into a program that runs on the
  server: in a terminal over ssh, or in the editor's Remote SSH window. Then open the board as in
  [The hub on your own server](../README.md#the-hub-on-your-own-server).
- **One more machine for agents.** The second text in [part 1](#1-copy-this).
- **Your program does not run in herdr or tmux.** That is fine for the setup. The fleet starts its
  own agents in herdr. It lists your own session as running outside the fleet and cannot message it.
- **Two programs side by side.** `agent-fleet init` writes a profile for each one it finds, and the
  rules in `fleet.toml` share the work out. Installed one later?
  [Compare your file with a new one](GUIDE.md#install). For one task:
  `agent-fleet spawn OWNER/NAME#123 --profile codex`.
- **A program paid by an API key.** Set up the fleet first, then
  [add a profile with the key](GUIDE.md#pay-with-an-api-key). Works for `claude` and `codex`.

## Steps for the agent

You are setting this up for a person. Do the steps in order and do each check. If a check fails and
the step does not say what to do, stop and show the person the error.

**Ask the person first:**

- before you install any program other than agent-fleet, and before anything with `sudo`. They asked
  you for agent-fleet itself, so step 2 needs no second question;
- to sign in themselves (GitHub, an agent program). Never ask for a password, a key or a code;
- before you make a service that starts by itself;
- which checkout to use, if you find more than one.

**Leave to the person:** a question whether to trust a folder, in any program's window.

If your own program refuses a command or asks for approval, give the person that command and why
you need it. Do not look for a way round it.

**Never:**

- print the token, read the token file aloud, or put a signed-in address into your chat;
- stop a program that you did not start;
- start a second hub where a fleet already runs;
- open the terminal view (`agent-fleet tui`) unless they ask.

### Step 1. Look at what is there

```sh
uname -s
for p in brew git gh cargo lsof herdr agent-fleet claude codex devin agy omp cursor-agent; do
  command -v "$p" || echo "missing: $p"
done
gh auth status
herdr session list
```

- `Linux` or `Darwin`: go on. Anything else is not supported.
- `agent-fleet` is there: run `agent-fleet ps`. If it answers, a fleet already runs. Do not start
  another; go to step 5.
- `brew` is there, on an Apple Silicon Mac or x86_64 Linux: step 2 installs with it, and it brings
  `git`, `gh`, `herdr` and, on Linux, `lsof`. Tell the person that it does. No `cargo` is needed.
- Otherwise, missing `git`, `gh`, `cargo`, `lsof` or `herdr`: tell the person which, and install
  them after a yes. `cargo` comes from https://rustup.rs.
- [Prerequisites](GUIDE.md#prerequisites) says what each is for. herdr's own guide for you is
  https://herdr.dev/agent-guide.md.
- `gh` is not signed in: ask the person to run `gh auth login`. You can go on without it, but the
  fleet cannot read issues or open pull requests until then.
- None of the agent programs is there: the fleet has nothing to start. Ask which one they have an
  account for.

### Step 2. Install

**With Homebrew:**

```sh
brew install kirmalyshev/tap/agent-fleet
agent-fleet --version
agent-fleet init
```

Give the full name: Homebrew trusts a third-party formula asked for that way. An update is
`brew upgrade agent-fleet`, run by hand on every machine of the fleet, so that all run one release.
A running hub and host go on to the new version by themselves.

**From source**, on a machine without Homebrew or one no release is built for (Intel Macs, ARM
Linux, Linux with a glibc older than 2.39). It updates itself from the clone:

```sh
mkdir -p ~/fleet
git clone https://github.com/kirmalyshev/agent-fleet ~/fleet/agent-fleet
cd ~/fleet/agent-fleet
cargo install --locked --path .
agent-fleet --version
agent-fleet init
```

The build takes some minutes; if your program limits how long a command may run, run it in the
background. Any folder that stays will do; keep the clone, updates are built from it. If `agent-fleet` is not found, add
`~/.cargo/bin` to `PATH`.

Either way:

`init` ends with a list of next steps. Follow this page instead; it does the same in more detail.

### Step 3. Start the hub and the host

The **hub** keeps the fleet's log. The **host** watches this machine's agents. Both run in herdr
panes, so they stay when you or the person leave.

If `herdr session list` shows no running session, start one:

```sh
nohup herdr server > /dev/null 2>&1 &
```

Make a workspace. The answer is JSON; the pane is `result.root_pane.pane_id`, such as `w1:p1`:

```sh
herdr workspace create --label fleet --no-focus
herdr pane run <pane> "agent-fleet hub"
herdr pane read <pane>
```

- It must say `listening on` and an address.
- `command not found`, or another copy of the program answers: use the full path in the panes,
  `~/.cargo/bin/agent-fleet` for a build from source, `$(brew --prefix)/bin/agent-fleet` with
  Homebrew.
- `Address already in use`: another program has port 7710. Leave it alone, and take another port:
  `agent-fleet hub --listen 127.0.0.1:7711`. The other commands find it by themselves.

Then the host, in a second pane (`result.pane.pane_id`):

```sh
herdr pane split <pane> --direction right --no-focus
herdr pane run <second pane> "agent-fleet host"
agent-fleet ps
```

`agent-fleet ps` must list this machine under `HOSTS`. If not, read the second pane.

After a restart of the machine, both must be started again. If the person wants that by itself, ask,
then follow [Run the hub and host as services](GUIDE.md#run-the-hub-and-host-as-services).

### Step 4. Connect the repository

```sh
cd <checkout of OWNER/NAME>
agent-fleet repo add OWNER/NAME
agent-fleet repo ls
```

No checkout yet: `gh repo clone OWNER/NAME`, in a folder the person agrees to. `repo add` refuses a
folder whose `origin` is another repository: find the right checkout, do not change `origin`.

### Step 5. Start the coordinator

If `agent-fleet ps` already shows a `coordinator`, go to step 6. Otherwise take the first program
on this list that the person has and is signed in to.

**Claude Code.** In a folder that is new to it, Claude Code first asks whether to trust the folder,
and the coordinator waits for the answer. Tell the person now that this question comes and that the
answer is theirs. Then make a pane in the repository and start it there (for several repositories,
`[coordinator] cwd` in [GUIDE.md](GUIDE.md) names one folder above them):

```sh
herdr workspace create --label coordinator --cwd <checkout> --no-focus
agent-fleet coordinator claude --pane <pane>
herdr pane read <pane>
```

If the pane shows the question, ask them to run `herdr`, open the workspace `coordinator` and
answer. Do not answer it yourself.

**Oh My Pi.** The same, but run the command in the pane:

```sh
herdr workspace create --label coordinator --cwd <checkout> --no-focus
herdr pane run <pane> "agent-fleet coordinator omp"
```

**Codex, Devin or Antigravity.** The fleet starts it, and it gets the coordinator's text as its
first message. `--profile` is `codex`, `devin` or `agy`:

```sh
agent-fleet spawn OWNER/NAME --title coordinator --name coordinator --level root-coordinator --profile codex --as agent:<hostname>/default/me
```

Check: `agent-fleet ps` shows `coordinator` with the role `root-coordinator`. That can take a
minute.

### Step 6. Give the person the board

```sh
agent-fleet ui --url
```

This prints the address without the token. Tell the person:

1. Run `agent-fleet ui` in your own terminal. It opens the board and signs you in.
2. The coordinator is on the board. Tell it what you want.
3. Questions for you come to **Inbox**.
4. What still waits for them, such as a sign-in or the question about the folder.
5. What you started and in which herdr workspaces, and that workers run without asking (`fleet.toml`).

If this machine is a server they reach over ssh, give them the steps in
[The hub on your own server](../README.md#the-hub-on-your-own-server). They run them, not you.

## Steps for the agent: a second machine

A fleet runs: its hub is on the **first machine**. You are on the **new machine**, and you add a
host here. There is still one hub. Do the steps in order and do each check.
[When a check fails](#when-a-check-fails) has the common cases.

The rules of [Steps for the agent](#steps-for-the-agent) hold here too: what to ask first, what to
leave to the person and what never to do. Also:

- ask before you restart the hub;
- the token goes from machine to machine only as a file. Never print it, never put it in a chat or
  in a command line.

In the commands, `USER@HOST` is the first machine, `NAME` is what `hostname` prints **here**, and
`SESSION` is the herdr session of the first machine's host.

### A. Look at both machines

Here, run the commands of [step 1](#step-1-look-at-what-is-there) and `hostname`. On the first
machine:

```sh
ssh -o BatchMode=yes USER@HOST '~/.cargo/bin/agent-fleet --version; ~/.cargo/bin/agent-fleet ps; ~/.local/bin/herdr session list || herdr session list'
```

- `ssh` asks for a password or fails: ask the person to set up a key login. Can this machine not
  reach the first one at all (it sits behind a home router)? Then the first machine must reach
  this one: see **the other way round** in step C. The person then runs on the first machine what
  this page runs there with `ssh`.
- `agent-fleet ps` **here** already answers, or there is a `token` or `hub` file in the data
  directory: this machine is in a fleet already, or runs its own. Stop and ask.
- `NAME` is already under `HOSTS` on the first machine: stop and ask. Two hosts must not share a
  name.
- `SESSION` is the `--session` of the first host's command or service; without one, the session
  that `herdr session list` shows as running, usually `default`. A spawn carries this name, and a
  host that serves another one never answers it.

The data directory is `~/.local/share/agent-fleet`, and on a Mac
`~/Library/Application Support/agent-fleet`. This page writes the Linux one: on a Mac, put the
other in its place, in quotes. All of this is for the default instance.

### B. Install

Do [step 2](#step-2-install) here. `init` writes this machine's own `fleet.toml`, with the
programs found here. If `agent-fleet --version` differs much from the first machine's, tell the
person. Do not start a hub here.

### C. Reach the hub

The hub listens on loopback and speaks plain HTTP. Keep it so, and take an SSH tunnel. If
`SESSION` is not `default`, start herdr here as `nohup herdr --session SESSION server > /dev/null
2>&1 &`, and give every `herdr` command `--session SESSION`. If it is `default`, start it as in
[step 3](#step-3-start-the-hub-and-the-host).

```sh
herdr workspace create --label fleet --no-focus
herdr pane run <pane> "ssh -N -o ExitOnForwardFailure=yes -o ServerAliveInterval=30 -L 127.0.0.1:7710:127.0.0.1:7710 USER@HOST"
```

The last `7710` is the hub's port on the first machine. If port 7710 is taken **here**, use
another first number, such as 7711, and tell the commands here where the hub is:

```sh
mkdir -p ~/.local/share/agent-fleet
echo http://127.0.0.1:7711 > ~/.local/share/agent-fleet/hub
```

**The other way round**, when only the first machine can reach this one. The person runs on the
first machine, and leaves it running:

```sh
ssh -N -o ExitOnForwardFailure=yes -o ServerAliveInterval=30 -R 127.0.0.1:7710:127.0.0.1:7710 you@NEW-MACHINE
```

**A private network** instead of a tunnel, only if the person has one that encrypts (such as
WireGuard) and wants it. The hub then gets a second address, and here the `hub` file holds that
address as `http://192.0.2.10:7710` (`192.0.2.10` stands for the first machine's private address).
On the first machine the hub runs like this; it refuses `0.0.0.0`:

```sh
agent-fleet hub --listen 127.0.0.1:7710 --listen 192.0.2.10:7710
```

### D. Give this host a token of its own

A `host:NAME` token may post only as this host and its agents. Tell the person that this needs a
short restart of the hub, and wait for their yes. Then, from here:

```sh
mkdir -p ~/.local/share/agent-fleet
ssh USER@HOST "~/.cargo/bin/agent-fleet mint-token host:NAME --out agent-fleet-NAME.token"
(umask 077; scp USER@HOST:agent-fleet-NAME.token ~/.local/share/agent-fleet/token)
ssh USER@HOST "rm agent-fleet-NAME.token"
ls -l ~/.local/share/agent-fleet/token
```

The last line must show `-rw-------`. **The other way round**, the person runs on the first machine:

```sh
agent-fleet mint-token host:NAME --out NAME.token
ssh you@NEW-MACHINE 'umask 077; mkdir -p ~/.local/share/agent-fleet'
scp NAME.token you@NEW-MACHINE:.local/share/agent-fleet/token && rm NAME.token
```

The hub reads new tokens only when it starts. Restart it the way it runs on the first machine:

- as a service: `ssh USER@HOST 'systemctl --user restart agent-fleet-hub'`, or on a Mac
  `launchctl kickstart -k gui/$(id -u)/agent-fleet.hub` in a shell there;
- in a pane: ask the person to press Ctrl-C in the hub's pane and to run the same command again.

Agents keep working meanwhile. Check, here: `agent-fleet ps` lists the fleet's `HOSTS`.

### E. Start the host

```sh
herdr pane split <pane> --direction right --no-focus
herdr pane run <second pane> "agent-fleet host"
agent-fleet ps
```

`<pane>` is the tunnel's pane; if the tunnel runs on the first machine, make a workspace here as in
step C. `agent-fleet ps` must list `NAME` under `HOSTS`; give it a minute. If `SESSION` is not `default`,
the command is `agent-fleet host --session SESSION`.

**As services**, only after the person's yes. Stop the two panes first (Ctrl-C in them: you started
them). Take the host's file from [Run the hub and host as services](GUIDE.md#run-the-hub-and-host-as-services),
with `SESSION` and its socket from `herdr session list`, and leave the hub's file out, with the
`After=` line. The tunnel needs one too, on the machine that opens it (the other way round: with
its `-R` part and `you@NEW-MACHINE`). On a Mac, use the launchd file from the same part of the
guide, with `/usr/bin/ssh` and these arguments. On Linux,
`~/.config/systemd/user/agent-fleet-tunnel.service`:

```ini
[Unit]
Description=agent-fleet tunnel to the hub

[Service]
ExecStart=/usr/bin/ssh -N -o BatchMode=yes -o ExitOnForwardFailure=yes -o ServerAliveInterval=30 -L 127.0.0.1:7710:127.0.0.1:7710 USER@HOST
Restart=always
RestartSec=5

[Install]
WantedBy=default.target
```

```sh
systemctl --user daemon-reload
systemctl --user enable --now agent-fleet-tunnel agent-fleet-host
loginctl enable-linger "$USER"     # keeps them running when logged out; may ask for sudo: ask first
```

A service has no password to type: the key login must work without a prompt. herdr's server must
run too after a restart of this machine.

### F. Connect the repository

Do [step 4](#step-4-connect-the-repository) here. A host runs spawns only in the checkouts
connected on its own machine.

### G. The person signs in

Ask them to do this themselves, on this machine:

1. `gh auth login`, if `gh auth status` fails. Their agents must be able to push.
2. In the checkout, start the agent program once (`claude`, `codex`, `devin` or `agy`), sign in,
   and answer its first questions. In Claude Code, that includes **Yes, I trust this folder and its
   repository**. Then leave the program.

The fleet never signs in and never answers these questions.

### H. One spawn as the check

From the checkout on this machine. `--profile` is a name from this machine's `fleet.toml`:
`sonnet` (Claude Code), `codex`, `devin` or `agy`.

```sh
cd <checkout>
brief=$(mktemp)
echo 'Run hostname, say which machine you are on, then stop. Change nothing and open no pull request.' > "$brief"
HERDR_SESSION=SESSION agent-fleet spawn OWNER/NAME --title "Check NAME" --name check-second --host NAME --profile sonnet --brief "$brief" --as agent:NAME/SESSION/me
```

The command waits for the host's answer, up to 10 minutes. `agent-fleet ps` must then show
`check-second` on `NAME`, and its pane the answer (`herdr pane list`, then `herdr pane read <pane>`). Then remove it:

```sh
agent-fleet retire check-second --as agent:NAME/SESSION/me
rm "$brief"
git branch -d check-second     # only if the branch is still there
```

Tell the person what still waits for them, which services or panes you started here and on the
first machine, and that workers run without asking (`fleet.toml`).

### When a check fails

| What you see | What to do |
|---|---|
| `error sending request` or `hub unreachable` | The hub is not reached. Is the tunnel running (`herdr pane read`), is the hub up on the first machine, and does the port in the `hub` file match the tunnel's? |
| From `ssh`: `Could not request local forwarding` or `remote port forwarding failed` | The port is taken on the near or the far end, often by an older tunnel. Take another port and write the `hub` file. Do not stop a program you did not start. |
| `401 Unauthorized: missing or wrong bearer token` | The hub was not restarted after `mint-token`, or the `token` file here is not the copy. Check its size and rights with `ls -l`, never print it. To mint again, first delete the line that starts `host:NAME` from `hub-tokens` in the hub's data directory. |
| `read token …: No such file` | The copy did not arrive: step D. |
| `not a host of this instance` | The name in `--host` is wrong, or the host has not reported yet. `agent-fleet ps` shows the names. |
| `no spawn.result … within 10 min` | The host is down, or it serves another session than `SESSION`. Read its pane. |
| `no checkout for OWNER/NAME on this host` | Step F, on the machine the spawn names. |
| `would ask to trust`, or `never showed its input prompt` with a screen below | The program waits for the person: signed out, a first question, or the folder. Step G. |
| `no profile "…" in fleet.toml` | Use a name from this machine's `fleet.toml`. |

### To take the machine out again

Retire its agents, stop its host and tunnel (`systemctl --user disable --now agent-fleet-host
agent-fleet-tunnel`), and delete the `token` and `hub` files here. On the first machine, delete the
`host:NAME` line from `hub-tokens` in the hub's data directory and restart the hub, so that the
token stops working.

## Any other program

The fleet starts only the programs with a name in brackets in the table. If yours is not one of
them, it can still do two things.

**Set the fleet up.** The steps above are ordinary commands. You need one program from the table
too, installed and signed in, for the workers and the coordinator.

**Give work to the fleet and follow it.** Anything that can run a command can use `agent-fleet`. It
says who it is, once per shell. `--profile` is a profile's name in `fleet.toml`:

```sh
export AGENT_FLEET_AGENT=agent:<hostname>/default/me
agent-fleet spawn OWNER/NAME#123 --profile sonnet
agent-fleet ps
agent-fleet tell <agent> FYI OWNER/NAME#123 "keep the old API"
```

What it does not get:

- Nobody can message it: `agent-fleet tell` refuses an agent that the fleet did not start or see.
  Look at `agent-fleet ps` and the board instead.
- The fleet does not see when it stops, asks something or uses up its limit.
- It has no kill guard. Tell it to stop processes only with `agent-fleet kill <pid>`.
- It does not own a worktree or a task. Let the agents that it starts do the work.
