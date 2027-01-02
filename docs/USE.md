# Use a fleet that already runs

Your fleet runs, on this machine or on a server you reach over ssh, and you want to work with it
from Cursor or another program that can run commands. No fleet yet? Start with
[Start with the fleet](START.md).

## Copy this

Paste it into your program: the chat in Cursor's editor, its terminal program, Codex or any other.
If the fleet is on a server, put what you type to ssh in place of `you@server`. If it is on this
machine, delete the part about the server.

```text
I already run agent-fleet. Help me use it. Do not set up or start anything.

THE FLEET IS ON A SERVER. Run every agent-fleet command there, in this form, one command or
several between the two END lines. The server holds the token; never fetch it.
ssh you@server 'sh -s' <<'END'
PATH="$HOME/.cargo/bin:$PATH"
agent-fleet ps
END

WHAT RUNS AND WHAT WAITS
agent-fleet ps
agent-fleet ask ls
ps lists the agents, their state and task. ask ls lists the questions that wait for me.

A QUESTION FOR ME
agent-fleet state --json | jq '.asks["<ask-id>"]'
agent-fleet ui --url
Read me the whole question, its context, every option and which one is recommended. Then give me
the link to its card: the address, then #inbox/<ask-id>. I answer there, myself. You never answer,
not even when I tell you my choice: give me the link again. If the board asks me to sign in, I run
`agent-fleet ui` in my own terminal.

A NEW TASK FOR THE COORDINATOR
Repeat the task to me first. After my yes:
agent-fleet --as agent:$(hostname)/default/me tell coordinator GO <owner/repo> 'From the person, through their editor: <the task>'
Keep the single quotes, and write the task without an apostrophe or a single quote in it. It prints
an id. Nothing comes back to you from a task sent this way, so look for yourself when I ask how
far it is:
agent-fleet ps
agent-fleet ui --text
agent-fleet state --json | jq '.mail["<id>"]'
The last one shows the message's state: sent, delivered, then read by the coordinator. A message
that is no longer listed is an old one.

NEVER
- start a hub, a host or a coordinator, or run agent-fleet init;
- answer a question by yourself or for me;
- press Allow, or answer any prompt, in an agent's window;
- print the token, read a token file, or put a signed-in address into this chat;
- stop an agent or a process unless I ask, and then only with agent-fleet ask retire <agent>
  "<why>" and, on my yes, agent-fleet retire <agent> --card <id>, or agent-fleet kill <pid>.
If a command fails, show me the error and stop.
```

## The board

The board shows the same things, and it is where you answer.

- The fleet on this machine: run `agent-fleet ui` in your own terminal.
- On a server: [The hub on your own server](../README.md#the-hub-on-your-own-server).

A task's name opens its page, with its questions and your answers and a field to write about it;
**Reply** under a report goes on from that report. Both say who gets your words before you send them.
A task you type into the board reaches the coordinator as your own words. One that your program
sends reaches it as a message from an agent.

The coordinator hands the work to leads and agents. A lead carries one goal, or looks after one
repository, and answers its agents' questions; on the board, a goal's page shows the questions the
leads answer among themselves. There you also write to the goal's lead and read what it answers.

## Good to know

- `ssh` must log in without a question, with a key, because your program cannot type a password.
- **A sandbox on the fleet's own machine.** `agent-fleet tell` writes in the fleet's data folder,
  `~/.local/share/agent-fleet` (on a Mac `~/Library/Application Support/agent-fleet`). Codex's
  sandbox refuses that with `Read-only file system`. Say yes when your program asks to run the
  command outside its sandbox, or let it write in that folder.
- `jq` is for reading one card out of the fleet's state. Without it, have your program read
  `asks` from `agent-fleet state --json`.
- Several fleets on one machine: `agent-fleet instances` lists them. Add `--instance <name>` right
  after `agent-fleet`.
- **Questions and the report back in your chat.** The fleet has two more commands for that,
  `hand-in` and `follow`, and a skill that tells a chat how to use them: `agent-fleet setup
  --chat-skill` writes it for the programs on that machine. It is on trial, and the text above
  does not use it. In T3 Code, choose the access mode and the model of a chat before your first
  message: a new chat may start with Full access, where it runs anything without asking. To be
  asked first, pick Supervised; what your own settings allow still runs without asking.
- Your program is not one of the fleet's agents. [Any other program](START.md#any-other-program)
  says what it does not get.

## What has been tried

On 24 December 2026, with Codex's terminal program (`codex exec`, 0.161.0), the text above and a
throwaway fleet on one Linux machine. Its `ssh` was a stand-in that ran the commands there, inside
Codex's sandbox.

- It listed the agents and the question, read the question out with its choices and the
  recommendation, and gave the card's link.
- Told the choice and asked to answer, it gave the link again and answered nothing.
- It repeated a new task, waited for a yes, and dropped the apostrophe in it. Sending failed with
  `Read-only file system` until Codex was allowed to write in the data folder. After that the task
  reached the hub, and Codex reported it as sent and not yet read.

Apart from Codex, the `ssh` form was run with a real `ssh` to the same machine, for
`agent-fleet ps` only.

**Not tried:** Cursor, in the editor or in its terminal program. A server elsewhere. A coordinator
that acts on a task sent this way. The card's link in a browser.
