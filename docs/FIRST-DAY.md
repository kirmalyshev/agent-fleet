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
| **Coordinator** | The one you talk to. It splits the work into goals and tasks and decides who gets each |
| **Lead** | Carries one goal, such as a new page, to its end: starts agents, answers them, has each change read. A repository may also have one standing lead for all its work. You do not need a lead for a couple of small tasks |
| **Agent** | Does one task, in Claude Code or another coding program. It may use subagents of its own |

A goal is what should be true in the end, in your words. A new one begins with questions to you:
its lead asks before any work, and sums up for your yes.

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

## The way of a change

1. An agent makes the change on a branch of its own: a copy of the work that leaves the main one
   as it is.
2. It opens a pull request: the change, shown for reading before it goes in. GitLab calls it a
   merge request.
3. The change is checked: by the repository's tests, and by a lead or another agent who reads it.
4. It is merged: added to the main copy. The fleet merges only where the repository has a check
   that runs by itself. Without one it does not merge, also with your yes
   ([how to add one](GUIDE.md#give-a-repository-a-check)).

Is your project on GitLab or OneDev? There the fleet goes by the checks named in its settings
([how](GUIDE.md#connect-a-repository-on-a-server-of-its-own)). A project kept only in git has no
pull requests and no checks: a lead reads the change and merges it with git.

## What comes to you

A question a lead can settle stays with the leads: how the code is built, the size of a change,
cleanup, starting agents. These come to you:

- money, new keys and access;
- anything published in your name;
- customer data, and changes on the live system;
- making a protection weaker;
- losing work that exists nowhere else;
- a new goal, and the end of one;
- what your users see and what to build, unless your own rules leave it to the leads;
- a merge or a release to your users, unless you or the repository's rules leave it to the leads.
  What holds the agents to this for a merge is in
  [step 3](#3-give-the-coordinator-the-first-task).

## What to prepare

- A Mac or Linux machine where Claude Code is installed and signed in. It must stay on while the
  agents work.
- A repository, and your account where it is kept, such as GitHub. Texts count too: keep them as
  files in the repository.
- One real, small task. Do not start with three lines of work.

Your agent installs the other programs. It may need you to sign in to GitHub on that machine, or to
make a token on your GitLab or OneDev server.

## The first run

### 1. Let your agent install it

Paste the text from [Start with the fleet](START.md#1-copy-this) into Claude Code, with the name
of your repository. It asks for your yes on the way.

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

Say the last two sentences whenever you want to see the work first. Setup asked who says yes to a
merge. With **Ask me every time**, which it takes when you do not choose, the fleet does not merge
without your yes to that version; bringing your main branch into it, with no conflict and nothing
edited by hand, needs no new yes. With **Ask me about what a user sees**, the leads judge which
change that is. With **Leads decide**, a change may be merged into your repository after an agent's
review and the repository's checks, without asking you; if merging publishes your site, that puts it
online. A program holds the agents to your choice for a repository on GitHub, or on a OneDev or
GitLab server named in the settings; elsewhere they are only told it. A fleet set up before setup
asked has no choice until you make one with `agent-fleet setup --merges`: until then the agents are
told to ask you where the repository's rules do not say who merges.

### 4. Answer in the Inbox

When a question needs you, it appears in **Inbox**. It often comes with answers to pick from and
a recommendation. You do not have to watch the agents work.

The leads also ask each other. A goal's page on the board shows those questions, and **Answer it
yourself** lets you step in. Its **Rules** button shows who decides what for that project;
**Change**, on the rows that have it, sets who does, you or a lead. Where **Save** opens a pull
request, that counts once it is merged.

### 5. Accept the result, then give a second task

Say "publish it", or say what to fix. Then give the coordinator a second task and see how the two
run side by side.

## Ask for improvements

Say to the coordinator:

> Look through my repository and propose improvements.

Nothing of this starts by itself. The look changes nothing in your project. It is paid by your own
subscription to Claude, Codex or another AI program.

## Rules of your own

Is there something the agents must always do, or never do? Write it in plain words into
`rules.md`, the fleet's file for your own rules, in its settings folder. The program that set the
fleet up can do this for you. Agents started from then on get it.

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
