# Explicit state machines

The rule is in [AGENTS.md](../AGENTS.md). The reference example is
[tests/state_machine_example.rs](../tests/state_machine_example.rs): a build that is queued,
building, broken or built. No product code uses it. Run it with
`cargo test --test state_machine_example`.

## When it applies

Something has three or more states, and you add it or change which states it has. Two states are
a `bool`. Flags that are independent of each other, where every combination is legal, stay
separate booleans. Existing code is not rewritten for this rule alone.

## The parts

| Rule | In the example |
|---|---|
| One value with named states | `enum State` |
| Data of one state lives on that state | `error` exists only in `Broken`, `commit` only in `Built` |
| One transition table | `next`: a `match` on `(state, event)` that ends in `_ => None` |
| Every writer checks the table | The field of `Build` is private to its module, so `apply` is the only writer |
| A refused move changes nothing | `apply` hands the event back; the caller reports it or drops it on purpose |
| A transition has no side effects | `next` is pure. Start a process or send a message after `apply` returns `Ok` |
| A late event is refused | Events carry `attempt`; the guards compare it with the state's |

State with more than one writer, such as a database column, keeps the one table, and each writer
asks it. A bulk write also names the source states in its condition.

The event fold (`State::apply`) reads a log that is already written, so there it refuses by
leaving the state as it is, or by recording the event as refused.

A state that a retry starts from, idle or reset included, keeps the last attempt and accepts only
a newer one. In the example `Queued` accepts any number only because nothing returns to it; a move
back to `Queued` would have to give it the last attempt.

A late event needs an attempt id only if a thing can be tried again. If every retry is a new
object, a final state already refuses the late event.

## Test it

Try every state with every event and compare with a list of the legal moves written in the test,
so a move added by accident fails. Add every new state and event to the test's lists: the
compiler does not ask for it. Add one test for a late event of an older attempt: the pair
looks legal, and only the id refuses it.

## In the code

The reference example is not product code. These are:

| Machine | Value | Table | Test of the legal moves |
|---|---|---|---|
| A PR's review loop (#454) | `ReviewState` in `src/pr_lifecycle.rs`: `NotRequired`, `Due`, `Requested`, `Running`, `Reviewed`, `Gone`, each with its own data | `pr_lifecycle::next`, the only writer; a move it does not list returns the state unchanged, and `Ended` refuses every event of the ended attempt | `the_review_table_lists_every_legal_move_and_no_other` tries every state with every review event |
| The coordinator's rotation on its machine (#458, #3163) | `Rotation` in `src/rotate.rs`: `Idle`, `Nudged`, `Rotating` (with its `Step`), `Vacant`, `Done`, `Failed`, each with its attempt | `next_rotation`, called by every writer under the file's lock | `rotation_transition_table_refuses_unlisted_and_late_moves`, `only_a_coordinator_that_is_up_ends_a_vacancy` |
| One restart of an agent's program | `Phase` in `src/restart.rs`: `Waiting`, `Exiting`, `AtShell`, `Starting`, `Proving`, `Restarted`, `Refused`, `Failed` | `Phase::next`, called by `Host::restart_move` | `the_restart_table_lists_every_legal_move_and_no_other` |
| Whose name a handoff's successor runs under (#1356) | `NameMove` in `src/handoff.rs`: `Own`, `Due`, `Taken`, on `Handoff::Replaced` | `handoff::next`, with the rest of the handoff | `the_table_lists_every_legal_move_and_refuses_the_rest`; a take of another successor is refused by its id |
| A standing lead (#1265) | `LeadPhase` in `src/state/leads.rs`: `Missing`, `Starting`, `Up`, `HandingOver`, `Retiring`, `Stopped` | `LeadPhase::next`, called by `LeadSlot::step` | `the_lead_table_lists_every_legal_move_and_no_other` |
| Who goes first on a host, a due update or a new merge gate (#1468) | `MergeOrder` in `src/run_mode.rs`: `Open`, `UpdateNext`, `GaveUp` | `MergeOrder::next`, called by `Run::order` | `every_order_event_pair_is_the_written_table` |
| A detached job (#1412) | `JobPhase` in `src/state/jobs.rs`: `Running`, `Ended`, `Lost` | `JobPhase::next`, called by `State::fold_jobs` | `the_job_table_lists_every_legal_move_and_no_other` |
| The directory of a merge gate's job (#3019) | `Seen` in `src/job.rs`: `Absent`, `Starting`, `Unstarted`, `Running`, `Done`, `Lost`, read from its files each time | `Seen::next`, called by `claim` under the lock `jobs.lock`; the job's own process signs on (`sign_on`) under it only from `Starting` or `Unstarted` | `the_directory_table_lists_every_legal_move_and_no_other` |
| How far a tell across hubs (#2570) or a question between agents (#2967) got | `TellPhase` in `src/state/chase.rs`: `Sent`, `Delivered`, `Read`, `Answered`, `Failed` | `TellPhase::next`, called by `State::peer_move` and `State::owed_move` | `the_phase_table_lists_every_legal_move_and_no_other` |
| How far the reminding of an unanswered one got (#2967) | `Chase` in `src/state/chase.rs`: `Quiet`, `RungOwer`, `ToldSender` | `Chase::next`, called by `State::owed_chase` and `State::peer_sent` | `the_chase_table_lists_every_legal_move_and_no_other` |
| A batch merge (#2006) | `BatchPhase` in `src/batch.rs`: `Open`, `Checking`, `Red`, `Done`, `Stopped`, each with its own data | `Batch::apply`, called by `State::fold_batches` | `the_batch_table_lists_every_legal_move_and_no_other` |
| A goal's phase (#2130) | `GoalPhase` in `src/state/goals.rs`: `Proposed`, `Open`, `Closing`, `Reached`, `Dropped` | `GoalPhase::next`, called by `State::fold_goals` | `the_phase_table_lists_every_legal_move_and_no_other` |
| Who answers for a goal (#2130) | `Answers` in `src/state/goals.rs`: `Nobody`, `Unconfirmed`, `Confirmed` | `Answers::next`, called by `State::fold_goals` and `State::goals_hear` | `the_answers_table_lists_every_legal_move_and_no_other` |
| A goal's stages (#3035) | `Course` in `src/state/goals/course.rs`: `None`, `Active` at a `Step` (`Placed`, `Interview`, `Summary`, `Understood`, `Design`, `Architecture`, `Breakdown`, `Work`), `Paused` at the step it left | `Course::next`, called by `State::fold_course` and, before it logs, by the hub through `State::refuses_course` | `the_course_table_lists_every_legal_move_and_no_other` |
| A start whose program has shown no turn yet (#3290) | `LeftOpen` in `src/spawn/pane.rs`: `Quiet`, `Said`, `Taken`, `Ended` with the dialog if one, `GivenUp`, `Unseen`; kept by the request's id in the spawn pass's memory, so a look of an older try answers nothing of a newer one | `LeftOpen::next`, called by `look_at_open` | `the_open_start_table_lists_every_legal_move_and_no_other` |
| A view of a pane on another machine (#2500) | `Stage` in `src/hub/panes/remote.rs`: `Asking`, `Live`, `Ended` with why | `Stage::next`, called by `asking` and `live`; the value lives as long as the browser's socket | `a_view_moves_only_as_the_table_says` |
| What a machine remembers of a page that types into its pane (#2879) | `Writer` in `src/pane_writer.rs`: `Idle`, `Writing`, `Held`, `GivenUp`, `Stopped`, each with up to where all is settled or the call under way; a late word of another try is refused by the call's number | `Writer::next`, called by `Page::step` | `the_writer_table_lists_every_legal_move_and_no_other` |
| What a page that types into a pane does with its inputs (#2879) | `Mode` in `web/src/paneMemory.ts`: `off`, `away`, `naming`, `open`, `shut`, `full`, `stopped`; an event of an older socket is dropped by `web/src/paneSocket.ts` | `MODES`, asked by `move` in `paneMemory` | `the table of what a page may type with lists every legal move and no other` in `web/test/paneMemory.test.ts` |
| Which of that page's sockets counts (#2879) | `Line` in `src/pane_writer.rs`: `Open`, `Away`, `Forgotten`; an older socket is refused by its number | `Line::next`, called by `Page::line_step` | `the_line_table_lists_every_legal_move_and_no_other` |
| The hub's reading of the decision book (#2191) | `Stage` in `src/hub/book.rs`: `Reading`, `Read`, `Failed` | `next`, called by `ReadingBook::step` | `reading_ends_once_and_says_how` |
| A change asked for on a goal (#2130) | `Asked` in `src/state/goals.rs`: `None`, `Waiting`; two states, a table as its moves depend on who and on which proposal | `Asked::next`, called by `State::fold_goals` | `the_asked_table_lists_every_legal_move_and_no_other` |
| A proposal (#2823) | `WorkProposalState` in `src/state/proposals.rs`: `Made`, `Accepted`, `Declined`, `Ended` | `WorkProposalState::next`, called by `State::fold_proposals` | `the_table_lists_every_legal_move_and_no_other` |
| The reminders of a question (#1750, #2823) | `Reminder` in `src/state/asks.rs`: `Asked`, `Reminded`, `Raised`, `Escalated` | `Reminder::next`, called by `State::move_reminder` | `the_reminder_table_lists_every_legal_move_and_no_other` |
| Whether a written decision stands (#2130) | `Standing` in `src/state/decisions.rs`: `Stands`, `Corrected`, `Struck` | `Standing::next`, called by `Book::apply` | `the_standing_table_lists_every_legal_move_and_no_other` |
| Whether an answer is a decision (#2130) | `Mark` in `src/state/decisions.rs`: `Decision`, `Comment`, `Settled` | `Mark::next`, called by `Book::apply` | `the_mark_table_lists_every_legal_move_and_no_other` |
| One run of `setup` (#2165) | `Run` in `src/cli/onboard/run.rs`: an attempt and a `State`: `At` one of `Step`'s `Looking` to `Proven`, `NeedsPerson`, `Failed` | `run::next`, called by `Record::apply` on the record read again under its lock | `the_setup_table_lists_every_legal_move_and_no_other` |
| Since when this machine has a fleet (#2968) | `Line` in `src/since.rs`: `SetUp`, `Since`, `Existing`, `TakenAway`; `NoFile` and `Unknown` are read, never written; from `Unknown` only `setup` leads out | `next`, called by `send` on the file read again under its lock | `the_table_lists_every_legal_move_and_no_other` |
| Since when a project is connected (#2968) | `When` in `src/connected_since.rs`, for each project in `repos-since.json`: `FromStart`, `Later`, `Away`; `asked` beside it only ever goes to yes | `next`, called by `with` on the file read again under its lock | `the_table_of_a_project_lists_every_legal_move_and_no_other` |
| A card about the worktrees from before the fleet, or from before a project was connected (#2968) | `Card` in `src/old_trees.rs`, in `old-trees.json`, or a file in `old-trees/` for each later project: `Asked`, `Deleting`, `Kept`, `Withdrawn`, `Done`; no file: none raised yet; a file nobody can read is refused, not taken for none | `next`, called by the host's pass (`src/leftovers/old.rs`) under its lock | `the_table_lists_every_legal_move_and_no_other` |

The attempt is the sha. A READY at a new sha starts the next attempt from any state (`Due`), and
`OpenPr.rounds` counts them. A late event of an older attempt does not move the state: a spawn,
a spawn result, a post or a verdict names its sha (or spawn id), and the table compares it with
the state's. The reducer only counts; asks and tells that follow from the count or the state
(the ask after round 3, the host's CHANGES tell) are written by the host after the fold.

The kept verdict (`VerdictState`, table `verdict_replaces`) has one more move. Each writer's
CHANGES at a sha stays open (`same_sha_changes`): the newest is the kept verdict, the others are
`OpenPr.other_changes`. A READY at that sha removes its own writer's and, from the root or a
reviewer made or named for the PR (`State::lifts_veto` decides, the table only reads it), every
one that is not a hold. A CHANGES by a lead of the task, or by the root, is a hold
(`State::holds`, #1377): only its writer or the root removes it. The verdict turns READY once
none is left. It is for a fix outside the code, such as the PR body, where the head never moves.
A READY older than a CHANGES leaves it, and a new head clears them all. The events stay in the
log.
