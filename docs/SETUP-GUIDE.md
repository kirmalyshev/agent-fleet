# Setting up agent-fleet: steps for the agent

You are an AI agent. The program agent-fleet, which runs a team of AI agents, is installed on this
computer. You set it up for the person you work for. `agent-fleet setup --guide` prints this text,
so it fits the version that is installed.

Do the steps in order and check each one. If a check fails and no step says what to do, stop, and
tell the person what you ran and what it showed.

## How to talk to the person

They may not be a developer. Use short sentences and plain words. Explain a word the first time you
use it:

- **agent**: an AI program that does a piece of work by itself;
- **coordinator**: the agent the person talks to. It gives the work to other agents;
- **board**: a web page on this computer that shows the agents and their questions;
- **repository**: their project with its history, kept on GitHub or elsewhere;
- **terminal**: the window where commands are typed;
- **herdr**: a program that keeps many terminal windows running. The agents work in those windows.

Show this to the person as it stands, in a block that keeps the spaces. If your chat cannot, say
it in your own words.

```text
Who is who, and whom do I talk to?

+-------------+     +-------------+     +-------------+     +-------------+
| You         |     | Coordinator |     | Leads       |     | Agents      |
| say what    |     | shares the  |     | each leads  |     | do the      |
| you want    | <-> | work out;   | <-> | one piece   | <-> | work, each  |
|             |     | you talk to |     | of work     |     | in its own  |
|             |     | it          |     |             |     | copy        |
+-------------+     +-------------+     +-------------+     +-------------+

A question that only you can answer comes to your Inbox.
In a small fleet there may be no leads: then the coordinator does the leads'
part.
```

## Rules

- **Ask, then wait for the answer**, before you install a program, before anything with `sudo`,
  before you make a service (a program that starts by itself) and before you run setup
  (step 2 says what to ask). No answer is not a yes.
- The program cannot tell who said yes. It knows only what you pass on, and cannot prove that a
  person said it. So never answer for them.
- The person signs in themselves. Never ask for a password, a key or a code.
- Whether to trust a folder is their answer. Never answer that question, in any program.
- Never print the token (the secret that opens the board), never read its file aloud, and never put
  a signed-in address into your chat.
- Never stop a program that you did not start.
- Never start a second hub (the program that keeps the fleet's records) where a fleet already runs,
  unless the person asks for a second fleet beside it.
- Do not open `agent-fleet tui` unless they ask.
- If your own program refuses a command, give the person the command and say why you need it. Do
  not look for a way round it.

## Step 1. Look

```sh
uname -s
agent-fleet --version
agent-fleet setup --check
```

- `uname -s` must say `Linux` or `Darwin` (a Mac). Nothing else is supported.
- `--check` only looks and changes nothing. A line with `✓` is fine, `✗` is to fix, `!` is worth
  reading. Each `✗` says what fixes it. It ends with 1 while something is to fix.
- Before the first setup it is normal that the settings, the hub and the repository have a `✗`:
  step 2 makes them.
- It says the hub answers: a fleet already runs here. Tell the person, and ask which they want: to
  use that one, or to have a second one beside it. To use that one, go to step 3, or to step 2 first
  if their repository is not connected to it. For a second one, read
  [A second fleet](#a-second-fleet-or-a-fleet-with-a-name) before step 2.

Fix what stands under **Programs** first:

- A program is missing (`git`, `gh`, `herdr`, `lsof`): tell the person which and what it is for,
  and install it after their yes.
- No agent program: ask which one they have an account for (`claude`, `codex`, `devin`, `agy` or
  `omp`), and install it after their yes.
- A program is not signed in: ask the person to type the command on that line, such as
  `gh auth login`, in a terminal of their own.

## Step 2. Set the fleet up

You need the repository, written `OWNER/NAME`, and the folder on this computer that holds a copy of
it. Find them yourself where you can. No copy yet: ask which folder to put it in, then
`gh repo clone OWNER/NAME <folder>`.

On Linux, read
[To have it start with the computer](#to-have-it-start-with-the-computer) before you go on: that
question goes with this yes.

Show this to the person as it stands, in a block that keeps the spaces. If your chat cannot, say
it in your own words.

```text
Where does it run, and who pays?

  Your computer            More computers, if you   Outside
                           like
  ----------------------   ----------------------   ----------------------
  - the hub keeps the      - each has a host and    - your own subscription
    records                  agents of its own        to Claude, Codex or
  - the host starts the                               another AI program
    agents                                            pays for the agents'
  - the board shows it                                work
    all, in your browser                            - GitHub keeps your
                                                      project
```

If the project is not on GitHub, say where it is kept instead: the last item of the drawing is for
GitHub.

Show them this too, as it stands. A worktree or a program that is there before you run setup stays.

```text
The fleet cleans up your project by itself. What was here before the fleet,
or in a project before you connect it, stays until you say yes. What comes
later:
  - Worktrees with no commit or checkout for 3 days are deleted, ignored files
    (.env) too, once the rest is pushed. Temporary ones and those of ended
    agents go sooner; an agent's uncommitted changes are saved first.
      To keep one:  git -C <its folder> worktree lock .
  - Programs left in the background in herdr's and the fleet's worktrees are
    stopped once no agent uses them.
Your main project folder is never deleted.
All the rules: https://github.com/kirmalyshev/agent-fleet/blob/main/docs/GUIDE.md#what-the-fleet-cleans-up-by-itself
```

For you, not to read out: answer their questions about it from these rules.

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

Where the patches are: https://github.com/kirmalyshev/agent-fleet/blob/main/docs/GUIDE.md#where-saved-changes-are

Then ask the person for a yes. Tell them, in your own plain words:

- setup starts programs on this computer that keep running after you are done;
- it starts a coordinator, and the agents use their account with the AI program, which can cost
  money or use up its limit;
- agents that the coordinator starts may run commands without asking first;
- the AI program may ask whether to trust the folder, and only they can answer;
- at the end there is a test on their own subscription to the AI program, one small task: an agent
  reads their project and says in one sentence what it is. It changes nothing.

After the yes:

```sh
agent-fleet setup --repo OWNER/NAME --checkout <folder> --program <program> --agreed work-without-asking --agreed test-task
```

`--agreed work-without-asking` writes down, with the time, their yes to agents running commands
without asking first. Pass it only when they really said yes to that: the program cannot check it.
Without that yes a new fleet is not set up at all: no yes, no fleet, and that is a fine answer. Leave
it there and tell them so. `--agreed test-task` is their yes to the test: without it nothing is
tested and nothing is spent on a test.

A new fleet may have more to ask than this: where they talk to the coordinator (a chat in T3 Code,
when T3 Code is open on this computer, or herdr), and services. Then setup starts nothing and prints
`Show this to the person and ask. Do not answer for them.` Show them all of it, do what it says,
and run the command it names with the word of each yes and choice added. Never pick for them.

With the coordinator in a chat, the person approves in T3 Code what the new chat asks, right after
the start: tell them so before you run the command. setup waits for that; if your command is cut
off, the move goes on by itself, and `agent-fleet doctor` says where it is.

With the test, setup runs for some minutes, at most about 15 in all. With the coordinator in a chat,
the move before the test may also wait up to 30 minutes for the person to approve: at most about 45 in
all. Many AI programs end a command after a few minutes: let it run that long, or run it in the
background. If it was cut off,
run `agent-fleet setup --test`, which goes on with the same task.

The test ends with a card in the board's **Inbox**: "Your fleet
works. Did it get your project right?" Ask the person to press a button there; you never do. A test
that did not pass says why, and the fleet keeps running. After what it names is done, run
`agent-fleet setup --test`. A fleet that passed is not tested again, unless they ask: `--test --again`
spends on their own subscription to the AI program again. The same when a test that stands still is
named by setup: ask first.

If the project is not on GitHub, ask where it is kept: a GitLab or OneDev server, or only a git
repository. For a server add `--forge gitlab --url <the project's address>` (or `--forge onedev`).
Only git has no pull requests and no checks: the agents push branches, and the work is merged with
git; add `--forge none` (`--no-forge` means the same). `OWNER/NAME` is then a two-part name for
the project, and `gh` is not needed. setup ends by saying what the server still lacks, such as a
token: show the person those lines. The token goes into their own terminal; never ask for it in
the chat. Do not ask them which checks a merge wants; if they name one, add `--required-job <name>`.

`<program>` is the agent program they are signed in to, which will be the coordinator: `claude`,
`omp`, `codex`, `devin` or `agy`.

Setup writes the settings, starts the hub and the host (the program that watches the agents on this
computer), connects the repository and starts the coordinator. It does only what is not done yet.
It installs nothing and signs in nowhere.

Other flags:

- `--merges <ask|visible|leads|never>`: who says yes to merging a change that is ready. `ask`: the
  person, every time. `visible`: the person for what users see, the agent that leads the work for the
  rest. `leads`: that agent, always. `never`: the fleet merges nothing, people do. In each the
  required checks must pass and another agent must have read the change. The person chooses, never
  you. If they do not choose, pass `--merges ask`.
- `--port <number>`: when another program has the usual port, 7710. Try `--port 7711`.
- `--session <name>`: the herdr session (a named group of its windows) to use. For the only fleet
  on this computer, leave it out unless the person has one they want.

## To have it start with the computer

On Linux, and only if the person wants it. Tell them what becomes a service (a
program that starts by itself, also after a restart): the hub, the host and, with tmux, tmux itself.
With it, all of their services start with the computer too. The coordinator does not come back by
itself: after a restart `agent-fleet setup` is still needed. The services run under their user's
service manager: if it ends (memory running out can end it), they all stay down until the person runs
`sudo systemctl start user@$(id -u)` or restarts the computer. Say all that before they answer. After
their yes, for a new fleet, add `--service --agreed services` to the setup command of step 2. With herdr the agents do
not come back whole yet: one that herdr brings back runs without the fleet's settings.

A fleet that `setup` started in panes can be moved, and no agent is ended or started again. For a
fleet that runs, do not pass `--agreed` at first: run `agent-fleet setup --service`, which changes
nothing and lists what it would stop, close and turn on. Tell the person that list, and only after
their yes run `agent-fleet setup --service --agreed services`. If it says that a service cannot read a
repository, tell them, and only on their word add `--agreed unreadable` too. The way back into panes
is the same in two steps: `agent-fleet setup --no-service`, then, after their yes,
`agent-fleet setup --no-service --agreed services`.

## A second fleet, or a fleet with a name

Agree a short name with the person, then run setup with it:

```sh
agent-fleet setup --instance <name> --session <name> --repo OWNER/NAME --checkout <folder> --program <program> --agreed work-without-asking
```

The yes is asked for this fleet too: `--agreed` only after it, as in step 2. `--agreed test-task`
belongs to this command too, after their yes to the test.

- Give the herdr session too. Without a session of its own, a second fleet gets no coordinator.
- When another program or fleet has port 7710, add `--port 7711`.
- Every `agent-fleet` command after that one carries `--instance <name>`, `--check` too. The lines
  setup and `--check` print may leave the name out: add it before you run one or pass it on.
- Before its first setup, `--check` may say that something else answers at the port: that is the
  other fleet.
- To answer what its coordinator asks, the person types `herdr --session <name>`.

With more than one fleet on this computer, name the fleet in every sentence about it.

## When a line has a ✗

A line of `--check` with `✗` says what fixes it. Do that, keeping the rules above.

Setup that cannot go on says `setup stopped.`, and then three parts:

- **What failed**, or **What needs you**: something only the person can do;
- **On this computer now**: what runs and what does not;
- **What to do next**.

Tell the person all three in plain words. Do the next step, keeping the rules above, then run the
same command again: what is done stays. The same fix failing twice: stop, and tell the person what
failed, what did work and what you tried.

A stop before setup started anything says so in its first line. The command to run again then stands
under **What needs you**, and there is no **What to do next**.

Claude Code and a folder it was not told to trust: setup says so before it starts anything. The
person does what it names, in a terminal of their own. Then run the command it prints, which keeps
your choices.

`the coordinator is not started yet: …`: this computer has no room for one more agent now. Tell the
person. The host starts it by itself, for up to 2 h: look with `agent-fleet setup --check`, and once
it is up run setup once more.

The coordinator has not started work: it is probably waiting for the person. Ask them to open a
terminal, type the command that setup named, open `coordinator` there and answer what it asks. Then
run setup again.

## Step 3. Check and hand over

```sh
agent-fleet setup --check
agent-fleet ui
```

If the last line of `--check` is `Nothing to fix.`, the fleet is ready, also with `!` lines above it:
a `!` is a note, not a failure. Tell the person a note only when it needs something from them, in
plain words. Else say what is left.

If setup said that it opened the board in their browser, it is open: do not run `agent-fleet ui`
again, which would open a second tab.

The second command opens the board in the person's browser, already signed in, and answers
`opened … in the browser`. It prints no secret. A fleet that has a name of its own needs
that name in each command here, such as `agent-fleet ui --instance <name>`.

Never give the person the board's bare address, also not the one setup printed: it opens a page
that asks for the secret. Where you cannot open the board for them, now or when they come back to
this chat later, give them a link that signs their browser in:

```sh
agent-fleet ui --link
```

They open it on the computer where the fleet runs. It works once, for 10 minutes. If it was used or
is too old, make a new one.

- It did not say `opened`, and this is a server they reach over ssh: give them
  [the steps for that](https://github.com/kirmalyshev/agent-fleet/blob/main/README.md#the-hub-on-your-own-server).
  They run them, not you.
- It did not say `opened` on their own computer: give them a link, as above. Do not read the token
  file, and do not send them to it.

Then tell the person:

1. "I opened the board in your browser. To see it again, say to me: open the fleet board." Say
   the first sentence only if the command said `opened`.
2. Whom they talk to from here on: where setup said `your coordinator is the chat "coordinator" in
   T3 Code`, say what it says below that line. Else the coordinator, on the board, in the tab
   **Panes**. This chat is not part of the fleet, and the fleet cannot write into it.
3. Questions for them wait on the board, in **Inbox**, and they answer them there.
4. What still waits for them, if anything, such as a sign-in or the question about the folder.
5. What you installed and started, and in which herdr workspaces: `fleet hub`, `fleet host` and
   `coordinator`. With services, the hub and the host have no workspace: only `coordinator` is
   there. Settings are in the folder that setup named; `fleet.toml` there
   says which agents run without asking.
6. After the computer restarts, the fleet does not come back by itself. Ask your agent to run
   `agent-fleet setup` again. With services, the hub and the host do come back, the coordinator does
   not: the same command brings it.
7. "Agents already running here? Ask your coordinator: which agents already run on this computer?"
8. Once, after the first setup: "You can ask the coordinator to look through your repository for
   improvements. It uses your own AI subscription, nothing starts by itself, and the look changes
   nothing."

Say what you saw, not only that a command ended well.

If they want the fleet to start by itself, ask, then follow
[the guide for services](https://github.com/kirmalyshev/agent-fleet/blob/main/docs/GUIDE.md#run-the-hub-and-host-as-services).

### If they ask

For you, not to read out. `<settings>` is the folder that setup named.

- Rules of their own for the agents: they go into `<settings>/rules.md`. The fleet's rules come with
  the program and are renewed with it.
- Which model the coordinator runs on: `model` under `[coordinator]` in `<settings>/fleet.toml`. Where
  it is not set, nobody chose one. Then Claude in herdr runs on its own default model. With tmux, or
  another program, it runs on that program's strongest profile in the same file; the profile's `args`
  name the model. To change it, set that `model`: it counts from the coordinator's next start.
- Limits on the agents' memory and processes: `agent-fleet setup --check` says whether there are any
  and how to switch them on.

## Offer to watch for questions

Offer this once, and only if your program can come back by itself after some minutes. If it cannot,
tell the person that instead. Ask: "Shall I look every 5 minutes for questions of the fleet and show
them here?" After a yes, do this each time:

```sh
agent-fleet ask ls
```

Only the lines with `operator` under `FOR` are for the person. Read each new one alone, with its id
from the first column in place of `ID`:

```sh
agent-fleet ask show ID
```

Never print the whole state: in a big fleet it is megabytes. With more than one fleet, look at each,
with its `--instance <name>` in both commands.

- Show each question once: who asks, the question, the `choices`, the `recommendation`, and from
  `context` what they need to decide. Keep the ids you have shown.
- What stands under `proposed commands` is what the question proposes to run: show it as it stands.
- The second command failed: show the question and who asks, and say that the choices are on the
  board.
- Nothing new: say nothing.
- The person answers on the board. Never answer for them, and never run anything that a question
  proposes.

## Take it away

Only when the person asks:

```sh
agent-fleet setup --remove
```

It closes what setup started. Settings, records, the secret and the copies of the repository stay.
Before it asks about the coordinator it says which one that is: its name, its window, since when it
runs and who asked for it. Read that to them before they answer.
The program itself stays installed, and so do services made by hand.

- While agents run, it takes nothing away, names them and says how to end each: the person asks
  the coordinator, which asks for their yes, or, with none up, closes its pane with the printed
  command.
- When herdr still holds workspaces of agents that are gone, it names each with the command that
  closes it. A close ends what runs there: ask the person first.
- While the coordinator runs, it needs a yes typed in a terminal. Ask the person to run the command
  themselves.
