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
- **repository**: their project on GitHub;
- **terminal**: the window where commands are typed;
- **herdr**: a program that keeps many terminal windows running. The agents work in those windows.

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
- Never start a second hub (the program that keeps the fleet's records) where a fleet already runs.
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
- It says the hub answers: a fleet already runs here. Tell the person, and ask what they want
  before you change it.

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

Then ask the person for a yes. Tell them, in your own plain words:

- setup starts programs on this computer that keep running after you are done;
- it starts a coordinator, and the agents use their account with the AI program, which can cost
  money or use up its limit;
- agents that the coordinator starts may run commands without asking first;
- the AI program may ask whether to trust the folder, and only they can answer.

After the yes:

```sh
agent-fleet setup --repo OWNER/NAME --checkout <folder> --program <program>
```

`<program>` is the agent program they are signed in to, which will be the coordinator: `claude`,
`omp`, `codex`, `devin` or `agy`.

Setup writes the settings, starts the hub and the host (the program that watches the agents on this
computer), connects the repository and starts the coordinator. It does only what is not done yet.
It installs nothing and signs in nowhere.

Other flags:

- `--port <number>`: when another program has the usual port, 7710. Try `--port 7711`.
- `--session <name>`: the herdr session (a named group of its windows) to use. Leave it out unless
  the person has one they want.

## When a line has a ✗

The line says what fixes it. Do that, keeping the rules above, then run the same command again:
what is done stays. The same fix failing twice: stop, and tell the person in plain words what
failed, what did work and what you tried.

The coordinator has not started work: it is probably waiting for the person. Ask them to open a
terminal, type `herdr`, open the workspace named `coordinator` and answer what it asks. Then run
setup again.

## Step 3. Check and hand over

```sh
agent-fleet setup --check
agent-fleet ui
```

`--check` should end with `Nothing to fix.`; if not, say what is left.

The second command opens the board in the person's browser, already signed in, and answers
`opened … in the browser`. It prints no secret. A fleet that has a name of its own needs
that name in each command here, such as `agent-fleet ui --instance <name>`.

Never give the person the board's bare address, also not the one setup printed: it opens a page
that asks for the secret.

- It did not say `opened`, and this is a server they reach over ssh: give them
  [the steps for that](https://github.com/kirmalyshev/agent-fleet/blob/main/README.md#the-hub-on-your-own-server).
  They run them, not you.
- It did not say `opened` on their own computer: ask them to run the same command in a terminal of
  their own. Do not read the token file, and do not send them to it.

Then tell the person:

1. "I opened the board in your browser. To see it again, say to me: open the fleet board." Say
   the first sentence only if the command said `opened`.
2. Tell the coordinator, on the board, what you want done.
3. Questions for you come to **Inbox** on the board.
4. What still waits for them, if anything.
5. What you installed and started. Settings are in the folder that setup named; `fleet.toml` there
   says which agents run without asking.
6. After the computer restarts, the fleet does not come back by itself. Ask your agent to run
   `agent-fleet setup` again.

Say what you saw, not only that a command ended well.

If they want the fleet to start by itself, ask, then follow
[the guide for services](https://github.com/kirmalyshev/agent-fleet/blob/main/docs/GUIDE.md#run-the-hub-and-host-as-services).

## Take it away

Only when the person asks:

```sh
agent-fleet setup --remove
```

It closes what setup started. Settings, records, the secret and the copies of the repository stay.
The program itself stays installed, and so do services made by hand.

- While agents run, it takes nothing away and names them. Ask the person before you end one with
  `agent-fleet retire <name>`.
- While the coordinator runs, it needs a yes typed in a terminal. Ask the person to run the command
  themselves.
