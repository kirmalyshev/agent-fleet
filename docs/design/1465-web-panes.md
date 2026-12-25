# Design: talking with agents in the web UI, in Orca's language (#1465, step 1)

Status: **approved by the operator on 2026-12-23, with one change: in the light theme the
terminal is light.** Built in the order below, one PR per step. Steps 1 (#1546), 2 (splits), 3
(composer and read-back) and 4 (the same parts in the Inbox) are built; pictures and files came
with #1713.

How it was looked at: Orca's source at commit `446c7c3f` (MIT) and the pictures its repository
publishes. **Orca itself was not run yet**: computer-use access to the app was not approved. So
every point about how Orca *feels* (speed, hover, drag, its light theme on a desktop) is
unchecked. Our board is shown over invented data.

Orca pictures: © 2026 Lovecast Inc., MIT ([licence](1465/LICENSE-orca)).

## What we have today

| 1440, dark | 1440, light |
|---|---|
| ![](1465/ours-panes-1440-dark.jpg) | ![](1465/ours-panes-1440-light.jpg) |
| ![](1465/ours-inbox-1440-dark.jpg) | ![](1465/ours-inbox-1440-light.jpg) |

| 390 Panes, dark | 390 Panes, light | 390 Inbox, dark | 390 Inbox, light |
|---|---|---|---|
| ![](1465/ours-panes-390-dark.jpg) | ![](1465/ours-panes-390-light.jpg) | ![](1465/ours-inbox-390-dark.jpg) | ![](1465/ours-inbox-390-light.jpg) |

## What makes Orca good for many agents, and what we lack

![](1465/orca-hero.jpg)

| # | Orca | Ours today |
|---|---|---|
| 1 | A sidebar row per agent with a state mark, the time, and the last thing it said (hero, left) | A row of buttons, `name · state`, wrapping to two or three lines |
| 2 | Unread is bold with a blue dot; "needs you" sorts first | No unread. A blocked lead looks like the others |
| 3 | Tabs and splits: several sessions at once ([below](#splits)) | One pane |
| 4 | A composer: several lines, paste of pictures and files, drafts, history (hero, bottom) | Type into the terminal |
| 5 | A question replaces the composer, where the agent is read | The question is on another tab |
| 6 | Keys for switching, splitting, searching | None outside the terminal |
| 7 | Scrollback, find, "jump to latest" | A `History` button, a snapshot, no find |
| 8 | A phone app that opens on "Needs you" | The desktop page, narrowed: the terminal is about 6 px text |

State marks (from the source, `AgentStateDot.tsx`): working is a spinner, waiting an orange
question bubble, done a green check until read and grey after, idle a hollow ring.

![](1465/orca-orchestration.jpg)

### Splits

![](1465/orca-split-anything.jpg)

### Terminal and composer side by side

![](1465/orca-chat-or-terminal.jpg)

### Phone

![](1465/orca-mobile-companion.jpg)

Orca has no key for "next agent that waits for me" (none among its key bindings). We add one.

## What we take and what we write

Orca is Electron, React, Tailwind, shadcn and zustand. Our board is Vite, React and Astryx. Its
sidebar, tabs and chat are tied to its store and IPC, so **most is written anew**.

| Part | Taken or new |
|---|---|
| State marks: which mark means what, the spinner's CSS (`AgentStateDot`, `AgentWorkingSpinner`) | Taken, restyled |
| Split resize: ratio arithmetic (`pane-split-drag-ratio.ts`) | Taken as is |
| Send or newline (`native-chat-send-shortcut.ts`) | Taken as is |
| Sidebar, splits, composer, palette, phone screens | New, after Orca's design |
| Terminal find | `@xterm/addon-search` (MIT, from npm) |
| Colours | Our Astryx theme. From Orca only the state colours: working amber, question orange, done green, unread blue |

A file that holds taken code starts with Orca's copyright line, the licence text goes in
`web/third-party/orca-LICENSE`, and the notice stays in the built page. No new request to any
third party, no telemetry, no server of theirs.

Not copied: Orca's native chat, which redraws the conversation from the agent's transcript. Ours
stays the real herdr terminal (#1397).

## The frame

The tab is **Panes** (#1714; step 1 called it Talk and put the agents in a list on the left). On a
computer the coordinator and the leads are **tabs above the terminal**, one large pane under them.
The board's own menu stays as the person left it: opening this tab folds nothing, and folding is
one choice for all tabs, kept over a reload. A phone keeps its list.

```
┌──────┬────────────────────────────────────────────────────────────────┐
│ menu │ Panes  ◌ Coordinator  ● pricing-lead 4m  ○ storage-lead     ⓘ │
│      │ ● blocked  History  Fit to this screen             split split │
│      │ ┌────────────────────────────────────────────────────────────┐ │
│      │ │ real terminal                                              │ │
│      │ └────────────────────────────────────────────────────────────┘ │
│      │ ● Which plan should the page show…      Answer  Open in Inbox  │
└──────┴────────────────────────────────────────────────────────────────┘
```

**Tab.** State mark, unread mark, name; the time only when the agent waits for you; the host only
when it is not the hub's own. One row: too many for the width scroll sideways, the open one in
view. The limits note is behind the ⓘ at its end.

**The question** of the shown agent is one line under the terminal (above a phone's key row): its
mark, its text cut to one line, **Answer** and **Open in Inbox**. Answer opens the Inbox's own card
in place; it closes after the answer or with Escape. The terminal keeps its height until then. An
answer on its way is a small card with its Undo; a given one is the line, with **Change**.

**Row** (the phone's list). State mark, name, time in this state. Second line: the open question's
text, else `domain · host`. There is no "last message" line: the hub does not send one.

**States** are the hub's: `working`, `blocked`, `done`, `idle`, `unknown`, plus `no terminal` and
`gone`. An open question by that agent shows the question mark whatever the state is.

**Unread** is kept per browser: the pane changed state or asked something since you last showed
it. Another device has its own marks.

**Order.** Of the tabs, the list and the number keys. The coordinator first, always. Then leads: asking or blocked, unread done, working,
the rest. A row does not move while the pointer or keyboard focus is in the list.

**Splits.** At 900 px of width and more, up to three panes, side by side or stacked, with a
draggable divider. Splitting watches, it never resizes a herdr pane. Each pane has one row above
its terminal. A split pane stops shrinking its text at 12 px: past that it scrolls. The focused
pane has the accent border, takes the typing and shows its question.

**Keys.** `Mod` is ⌘ on a Mac, Ctrl elsewhere. A browser keeps ⌘1–9, ⌘T and ⌘W, so switching
uses `Alt` (Option), read by physical key. The board's keys are one table, `web/src/keys.ts`
(#1560); `?` lists them. A chord below that the board takes no longer reaches the program in the
pane, and does nothing while a dialog is open.

Built, in Panes:

| Keys | Does |
|---|---|
| Alt+1…9 | Agent by row |
| Alt+J | Next agent that waits for you |
| Alt+Backquote | Back to the previous agent |
| Alt+T | Focus the terminal |
| Alt+O | Open pane, from a question's card in the Inbox |
| Alt+I | Focus composer |
| Alt+U | Read back (history) / return to live |
| Mod+F | Find, while reading back |
| Alt+/ | All keys, the `?` list |
| Alt+D / Alt+Shift+D | Split right / down, at 900 px and wider |
| Alt+[ / Alt+] | Previous / next split |
| Alt+W | Close split |
| Mod+K | The command menu; on Panes it also lists the agents, so a name and Enter open one. Taken from the terminal too |

The board's other keys work on Panes while the focus is not in a field or the terminal: `?`, `C`
(Start new), `G` then a letter, `J` `K` and Enter over the rows, and on a question's card `1`…`9`,
Enter, Mod+Enter and `Y`. `Ctrl+Shift+.` leaves the terminal.

The measure of done, by keyboard: Alt+1, type the task, Enter; Alt+J to the lead that waits;
press its option's number, or type and Enter; Alt+Backquote back.

## Terminal colours

The terminal follows the board's theme (decided by the operator, 2026-12-23). In the light theme:

- The 16 ANSI colours are a light palette of our own.
- 256-colour and truecolor values that programs send are mapped for a light background: the hue
  stays, the lightness turns over. A program's dark coloured background becomes a light tint.
- Text meets WCAG AA (4.5:1) against what is behind it, bold, dim, inverse and coloured
  backgrounds included.

The dark theme shows colours as sent.

## The composer

- A box under the terminal that grows to 8 lines. It sends the text as one bracketed paste, then
  Enter. Desktop: Enter sends, Shift+Enter is a new line. Phone: Enter is a new line, the button
  sends. An input method's composing Enter never sends.
- A draft per agent, kept in this browser. ↑ on the first line brings back what you sent here.
- **It does not send into a menu by accident.** While the pane is `blocked` (a permission prompt
  or a choice on screen), a paste plus Enter would pick whatever is highlighted. Then Enter does
  not send; the composer says so and shows keys: 1 2 3 ↑ ↓ Enter Esc. "Send text anyway" is a
  click. This relies on the host's `blocked` being right; where it is late, the risk stays.
- Typing straight into the terminal works as today.
- **Pictures and files** (decided by the operator, 2026-12-23): the browser uploads to the hub,
  which writes the file on its machine and puts the path in the composer. Images and text files,
  10 MB each, removed after 7 days. Anyone who holds the shared token can upload. New server
  work, so its own PR.

**A question from that agent** shows as a card above the composer: the Inbox's own card, with its
Undo. Answering there and in the Inbox is one code path.

## Reading output

- Scroll up at the top of the live screen, or Alt+U, opens the read-back: herdr's last 2000
  lines. A bar says "Reading back" with **Jump to live** and Find.
- While reading back, new output raises a "New output" pill. The view does not jump.
- On a narrow screen read-back text wraps to the screen's width, so it reads at 13 px.

## Phone (390)

Two screens. **List**: "Needs you" first (questions, answerable there), then the agents.
**Agent**: a back arrow with the count of others waiting, then **Read** (wrapped recent output,
the default) or **Screen** (the exact terminal, pan and pinch), the question card, the composer.
A key row (Esc, Tab, ↑, ↓, Enter, Ctrl+C; also 1 2 3 while the pane is `blocked`) sits above the phone’s keyboard. No splits. This layout is used below 900 px of width.
On a phone the question card, in the list and above the composer, shows its note field and Send
only after a tap on "Write a note".

`Fit to this screen` stays, off by default, with its warning: it changes the pane's size in herdr.

## One set of parts

| Part | Panes | Inbox | Kanban and elsewhere |
|---|---|---|---|
| `StateMark` | row, header | card's asker | agent cells |
| `AskCard` (today's card) | above composer | the list | |
| `Composer` | under terminal | the note field, without terminal keys | the note field |
| `PaneView` | main area, splits | "Open pane" (Alt+O) goes to Panes | link to Panes |

The Inbox keeps its cards, number keys and Undo. It gains "Open pane" for an asker that has a
seat.

## Empty, loading, lost

| State | Shows |
|---|---|
| Loading | Skeleton rows; the frame does not jump |
| No coordinator or lead up | "Nobody to show", and the command that starts a coordinator |
| Connecting | The last screen dimmed over the terminal's own background, faint grey lines still readable (less dim than drawn), a thin progress line |
| Connection lost | A banner "Reconnecting"; composer keeps the draft, Send is off |
| Pane closed or agent left | The reason, and the next occupant when there is one |
| No terminal (other host, not herdr) | The reason; its question is still answerable here |

**Notifications.** The tab title and favicon show how many wait. A system notification is opt-in,
and browsers allow it only on `localhost` or HTTPS, so not on another device over plain HTTP.

## What stays as it is

Real herdr terminals. Opening or splitting never resizes or takes over the operator's terminal.
The shared token and sign-in. Works from another device on the network. Panes are still only the
coordinator's and the leads', on the hub's machine.

To check while building: a pane under a second (the socket opens on row focus); typing with no
visible delay; whether a program takes Enter right after a paste.

## Build order

1. Frame: list, state, unread, one pane, keys, phone list.
2. Splits.
3. Composer and read-back.
4. The same parts in the Inbox.
5. Pictures and files (hub endpoint).

**Step 1 as built** (#1546) differs from the text above:

- A phone's card shows its note field at once. There is no Read view (step 3).
- The phone layout is the board's own, below 768 px, not 900.
- One pane's font stops at 12 px; past that it scrolls.
- Loading shows no skeleton rows, and "Nobody to show" has the command as plain text.
- The tab title and favicon do not count who waits; there are no notifications.
- Nothing is taken from Orca yet, so there is no Orca licence file in `web/`.

**Step 2 as built** differs from the text above:

- All splits go one way, side by side or stacked; the other split key turns them.
- One pane has no heading of its own, since its tab names it: the state sits on the History row.
  Two or more panes each have their own.
- There is no composer yet: the focused pane has the accent border and takes the typing.
- **Fit to this screen** is offered in the focused pane only.
- A split pane has one row above its terminal: name and state, History and Fit as icons with the
  resize warning in Fit's tooltip, and the split buttons. Its one frame is the pane's.
- A view lower than its terminal keeps the cursor's row in sight.
- A pane is dragged no narrower than 260 px and no lower than 160 px; where three do not fit,
  the row of panes scrolls.
- The split is kept while the page lives, not over a reload.
- The divider is Astryx's own, so Orca's resize arithmetic is not taken.

**Step 3 as built** differs from the text above:

- A send is one `send` message; the hub pastes, then types Enter. It refuses while its own state has
  the agent `blocked`, unless the person chose **Send text anyway**.
- A file in the composer is a tile there and goes with the message; its path is not written into the
  field.
- An agent's question card is above the composer on a computer; on a phone it is where it was.
- A phone is the board's own layout (below 768 px). It has Read and Screen; the question's note
  field shows at once, and the list is unchanged.
- The send-or-newline rule is written anew, so nothing is taken from Orca and there is still no
  Orca licence file.
- A phone's Read is the last 200 lines, not the whole history: it is sent again as output comes.
- Read-back keeps the line breaks the multiplexer gives: a line it wrapped at the pane's width
  stays broken there on a narrower screen.

**Step 4 as built** differs from the text above:

- **Open pane** goes to the agent the card names, the lead when there is one and else the asker,
  where that agent has a seat with a terminal. It is a link on the row of the name and age, or
  under a Kanban question's, which are inside the button that opens it.
- The state mark is `StateMark`. Stuck is a red triangle and down a grey struck circle. Task
  states, and the status list under a sent task, keep their dots.
- The title counts the open questions as the menu does, and the icon gets an orange dot. There are
  no notifications.

## Decided

On 2026-12-23: the terminal is light in the light theme; pictures and files are built as
described above; the Alt chords in the table are the board's, and the pane gets the rest.

## Screens

Drawings of these screens, light and dark, beside Orca and the board as it was before step 1, are
in [#1475](https://github.com/kirmalyshev/agent-fleet/pull/1475), which is not to be merged:
they stay on its branch `af-lead-1465-screens` (`docs/design/1465/screens/`). All rows in them are invented,
and they use fallback fonts.
