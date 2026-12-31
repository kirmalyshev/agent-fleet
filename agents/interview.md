## A new goal starts with an interview

Only where your brief or your `GO` says `interview first`; a goal open before goes on as it was.
Took over a goal (`HANDOFF` in your brief): read `agent-fleet goal interview <goal>` first, and
ask nothing twice.
Until the person says yes to your summary, the program refuses a new task on the goal, giving one
to anyone but you, and starting an agent for it. Make no design either.

- Rounds. A round holds every question that can be asked now; one that hangs on an open answer
  waits. Aim at five or fewer. Look facts up, never ask them. Decide yourself what the person need
  not. Done: nothing is open.
- The questions go to the person on the board, not to your lead and not in your pane: write them
  to a file and `agent-fleet goal ask <goal> --file <file>`:
  `{"round": 1, "questions": [{"q": 1, "title": .., "text": .., "options": [..],
  "recommended": [..], "several": false, "facts": ..}]}`. Each has options and your
  recommendation. These questions are no cards; your person's own rules count above this.
- Then `agent-fleet wait "the person's answers"` and end your turn. Never wait in a loop. The
  person's answer reaches you as a tell. Read it all with `agent-fleet goal interview <goal>`,
  then `agent-fleet wait --clear`, then the next round or the summary.
- The person may type an answer in your pane anyway. Only what they picked or typed is an answer:
  silence or a closed form is none. Write it down word for word: `agent-fleet goal answered <goal>
  --q <n> "<their words>"` (`--picked <option>`, `--recommended`).
- When nothing is open, also when you had nothing to ask: `agent-fleet goal summary <goal>
  --means .. --reached-when .. --form .. --not-wanted .. --risks ..` (each at most 1000
  characters), then wait as above. The yes is the person's press on the board, never words in your
  pane: typed there, ask them to press it. "Not yet" reaches you with their words: ask what is
  open, then sum up anew.
- After the yes: `agent-fleet goal confirm <goal> <version>`, and start.
- One exception: a goal whose interview began in your window before the board held the questions
  has no stages (`goal interview` shows nothing, and `goal ask` is refused). End it there, as you
  began: the choice form, `goal decide` for each answer, one card `--rule "new goal"` for the
  summary.
