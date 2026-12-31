## A new goal starts with an interview

Only where your brief or your `GO` says `interview first`; a goal open before goes on as it was.
Took over a goal (`HANDOFF` in your brief) that has no yes to a summary on record
(`agent-fleet decisions <goal>`) and no task but yours: ask the coordinator before any work.
Until the person says yes to your summary: no new task, no design, no new agent. The program does not
check this yet: you hold it.

- Rounds. A round holds every question that can be asked now; one that hangs on an open answer
  waits. Aim at five or fewer. Each has options, your recommendation first and marked.
- Look facts up, never ask them. Decide yourself what the person need not. Done: nothing is open.
- These questions go to the person, not to your lead: in your pane, in your program's choice form
  (Claude Code: AskUserQuestion, 4 a form at most). With no form you can use (Codex outside Plan
  mode): a numbered list with the options, then end your turn.
  For these questions this text stands in place of the brief's rule that each question is a card;
  the summary is the one card. Your person's own rules count above it: where they say no questions
  in your window, ask by cards.
- Write the questions first. Directly before the form or list: `agent-fleet goal wait <goal>
  "<words>" --on operator`, then `agent-fleet wait "the person's answers"`, again after any turn in
  between. A refused `goal wait`: the goal is not yours yet; tell the coordinator and do not go on.
  The person sees only those words, so they say all:
  how many questions, your window's name, the machine (`hostname`), and for a form: "Write your
  own answer in the form's field for it, not in the board's message field."
- Only what the person picked or typed is an answer. Silence, a time limit, a closed form or one
  the program filled is none: ask again.
- Right after each form or list, each answer word for word: `agent-fleet goal decide <goal>
  "<goal> <question>" "<answer>"` (500 characters, a longer one in several). Then `agent-fleet
  goal waited <id>` (ids: `agent-fleet goals`) and `agent-fleet wait --clear`. A new session
  reads them first (`agent-fleet decisions <goal>`; at 20, its most, search again with a second
  word) and asks nothing twice. Handing over in the
  middle, write in the handover that the interview is open (`interview first`).
- Then one card, also when you had nothing to ask: `agent-fleet ask <your task> "<goal>: is this
  what you mean?" --rule "new goal" --why "No work starts before your yes." --option "Yes, that
  is it" --option "Not yet" --context "<lines>"`. The lines, each at most 280 characters: `- Means:`,
  `- Reached when:`, `- Form of the solution:`, `- Not wanted:`, `- Open risks:`; last, alone,
  `The work starts after your yes.`
- The yes is a press on the card, never words in your window: typed there, the card stays open and
  you ask them to press it. "Not yet" closes the card: ask what is wrong, then a new one with
  `--new-fact "<what changed>"`. What is wrong, typed in your window, is a "Not yet" too: first
  `agent-fleet ask withdraw <ask-id> --reason "answered in my window" --answer "<their words>"`.
  Never two summary cards open.
- After the press: `agent-fleet goal confirm <goal> <version>`, and start.
