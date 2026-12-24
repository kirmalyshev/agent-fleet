# Your first day with agent-fleet

You say what you want to a coordinator. It hands the work to AI agents and watches them. You
decide the things that are yours to decide.

This page is for somebody who already works with Claude Code. You do not need to be a developer.

## Do you need it

| Your situation | What to use |
|---|---|
| One big task that you finish in one sitting, such as a month's content plan | Claude with subagents. It is enough, and agent-fleet would only add work |
| Several lines of work that run for days, and you keep switching windows to remember where each stopped | agent-fleet |
| Some of the work is done in Claude Code and some in another coding program, such as Codex or Antigravity | agent-fleet: their tasks and questions are in one place |
| A Telegram bot or another chat bot | Another tool. agent-fleet is not connected to chat bots |

## Who does what

| Who | What they do |
|---|---|
| **You** | Set the goal, answer questions, accept the result |
| **Coordinator** | The one you talk to. It splits the goal into tasks and decides who gets each |
| **Lead** | Runs one line of work, such as the website, and checks what its agents made. You do not need one for a couple of small tasks |
| **Agent** | Does one task, in Claude Code or another coding program. It may use subagents of its own |

## What to prepare

- A Mac or Linux machine where Claude Code is installed and signed in. It must stay on while the
  agents work.
- A GitHub account and a repository. Texts count too: keep them as files in the repository.
- One real, small task. Do not start with three lines of work.

Your agent installs the other programs. It may need you to sign in to GitHub on that machine.

## The first run

### 1. Let your agent install it

Say this to Claude Code, with the name of your repository:

> Install agent-fleet from https://github.com/kirmalyshev/agent-fleet. Follow the README,
> including "If an agent installs this for you". Connect my repository OWNER/NAME, start a
> coordinator and give me the address of the web board.

### 2. Open the board

Say:

> Open the agent-fleet web board for me, signed in.

Is the fleet on a server you reach over ssh? Then follow
[The hub on your own server](../README.md#the-hub-on-your-own-server) instead.

You need two tabs. **Inbox** holds the questions for you. **Panes** is where you talk to the
coordinator.

### 3. Give the coordinator the first task

In **Panes**, open the coordinator. Say what should come out, what not to touch and what you
decide. For example:

> Update the services page: add three packages with the prices from prices.md. Do not change the
> design. Show me the text and the page before anything is merged or published. Ask me and wait.

Say the last two sentences whenever you want to see the work first. Without them, the fleet may
merge a change into your repository after an agent's review, without asking you. If merging
publishes your site, that puts it online.

### 4. Answer in the Inbox

When a question needs you, it appears in **Inbox**. It often comes with answers to pick from and
a recommendation. You do not have to watch the agents work.

### 5. Accept the result, then give a second task

Say "publish it", or say what to fix. Then give the coordinator a second task and see how the two
run side by side.

## An example: a site, posts and a new market

This is an example, not a recording of a real run. You tell the coordinator:

> By the end of the month: update the services page, write 8 posts for a social network and build
> a page for a launch in a new market. I approve all texts. Ask me before anything is merged or
> published.

| Who | What happens |
|---|---|
| Coordinator | Proposes three lines of work and their order, with a lead for each |
| **You** | **Decide:** agree, or change the order |
| Website lead | Gives one agent the text and another the layout, and checks both |
| Content lead | Asks its agents for topics first, and for texts later |
| **You** | **Decide:** pick the topics |
| **You** | **Decide:** approve the texts |
| Launch lead | Builds the page and finds a question it cannot settle: prices in the local currency or in dollars |
| **You** | **Decide:** answer in the Inbox |
| Coordinator | Follows the work and tells you when it is ready |
| **You** | **Decide:** approve publishing. You post the social network posts yourself |

## How it differs from Claude with subagents

What you get:

- The work does not live in one conversation. You can close the board and come back tomorrow.
- A task has one owner, so two agents do not do the same thing.
- When an agent stops or runs out of usage, its lead or the coordinator is told. You do not find
  out by chance an hour later.

What it costs:

- You have to set it up and keep it running.
- The coordinator and the leads use up your usage limits too.

On a single task this does not pay off.

## Before you rely on it: Claude's rules

agent-fleet starts the ordinary Claude Code under your own sign-in. The published pages do not
say directly whether this kind of automation is allowed on a personal plan:

- [Claude Code: legal and compliance](https://code.claude.com/docs/en/legal-and-compliance)
- [Consumer terms of service](https://www.anthropic.com/legal/consumer-terms), which limit
  automated access

Before you use it for work, ask Anthropic, or use an API key. An API key is billed separately.

## How to tell if it is worth it

Take two similar tasks. Do one your usual way and one with agent-fleet. Compare four things:

1. How much time passed.
2. How often you were interrupted.
3. How much usage it took.
4. How much you had to correct.

If there is no difference, stay with your usual way.

For everything else, see [the guide](GUIDE.md).
