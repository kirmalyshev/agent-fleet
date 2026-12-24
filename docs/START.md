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
| Cursor (`cursor`) | not tried | open, see below | open, see below | not seen to work | no |
| Gemini CLI | not tried | no | no | no | no |
| Copilot | not tried | no | no | no | no |
| OpenCode | not tried | no | no | no | no |
| Grok | not tried | open, see Cursor | open, see Cursor | no | no |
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
- **Cursor**: its terminal program is now called Grok Build, and an update replaces `cursor-agent`
  with `grok`. The fleet looks for `cursor-agent`. Whether it will take the old one, the new one
  or both is not decided. See [Cursor agents](GUIDE.md#cursor-agents).

Your program has a "no" under worker? Read [Any other program](#any-other-program).

## 3. Your case

- **Everything on one laptop.** Use the text above as it is. Agents stop while the laptop sleeps.
- **A server, and an editor on your laptop.** Paste the text into a program that runs on the
  server: in a terminal over ssh, or in the editor's Remote SSH window. Then open the board as in
  [The hub on your own server](../README.md#the-hub-on-your-own-server).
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
for p in git gh cargo lsof herdr agent-fleet claude codex devin agy omp cursor-agent; do
  command -v "$p" || echo "missing: $p"
done
gh auth status
herdr session list
```

- `Linux` or `Darwin`: go on. Anything else is not supported.
- `agent-fleet` is there: run `agent-fleet ps`. If it answers, a fleet already runs. Do not start
  another; go to step 5.
- Missing `git`, `gh`, `cargo`, `lsof` or `herdr`: tell the person which, and install them after a
  yes. [Prerequisites](GUIDE.md#prerequisites) says what each is for. herdr's own guide for you is
  https://herdr.dev/agent-guide.md. `cargo` comes from https://rustup.rs.
- `gh` is not signed in: ask the person to run `gh auth login`. You can go on without it, but the
  fleet cannot read issues or open pull requests until then.
- None of the agent programs is there: the fleet has nothing to start. Ask which one they have an
  account for.

### Step 2. Install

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
- `command not found`, or another copy of the program answers: use the full path,
  `~/.cargo/bin/agent-fleet`, in the panes.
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
answer is theirs. Then make a pane in the repository and start it there:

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

## Any other program

The fleet starts only the programs with a name in brackets in the table. If yours is not one of
them, it can still do two things.

**Set the fleet up.** The steps above are ordinary commands. You need one program from the table
too, installed and signed in, for the workers and the coordinator.

**Give work to the fleet and follow it.** Anything that can run a command can use `agent-fleet`. It
says who it is, once per shell:

```sh
export AGENT_FLEET_AGENT=agent:<hostname>/default/me
agent-fleet spawn OWNER/NAME#123 --profile claude
agent-fleet ps
agent-fleet tell <agent> FYI OWNER/NAME#123 "keep the old API"
```

What it does not get:

- Nobody can message it: `agent-fleet tell` refuses an agent that the fleet did not start or see.
  Look at `agent-fleet ps` and the board instead.
- The fleet does not see when it stops, asks something or uses up its limit.
- It has no kill guard. Tell it to stop processes only with `agent-fleet kill <pid>`.
- It does not own a worktree or a task. Let the agents that it starts do the work.
