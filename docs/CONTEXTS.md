# Contexts and words

Which part of the code owns which rule, and what the words mean. A rule lives in its context;
the others ask it and do not write it again. The file list is the
[code map](../CONTRIBUTING.md#code-map).

| Context | Owns | Ask |
|---|---|---|
| Agents | who is up, in which life, under which name and lead; whom the board names by themselves | `State::life`, `State::current`, `State::chain`; `State::board_seats`, `State::folded_under` |
| Worktrees | who owns a tree, when it may go (only on positive proof) | `tree::owners`, `tree::tree_of`, `tree::may_retire`; for one tree on this machine `worktree::tree_at` |
| Review and merge | a PR's READY, review, verdict and merge; who says yes to it (`MergeMode`, `merge/mode.rs`) | `pr_lifecycle::next`, `State::open_pr`; who wrote it `pr_lifecycle::author`; its worker's repository and profile `review::worker_repo`, `worker_profile`; a batch merge's moves `batch::Batch::apply` |
| Tasks and asks | work and its owner, questions, their reminders and the three lead levels they climb | `state/tasks.rs`, `state/asks.rs`: whom a question waits on `State::answerer`, the named lead of a project `State::project_lead` |
| Spawns and handoffs | a request and its one answer, the trees it names; a profile held back because its agents never start | `Spawn::trees`, `landed`, `fleet_made`, `stands`; `handoff::next`; `State::profile_held`, `stall::next_breaker` |
| Goals | what the fleet works towards: a goal's phase, lead, words and versions, the change asked for, its tasks' numbers, what waits for the person, its marks and links, the order of the projects, and the project lead's check of a proposed goal. Other contexts tell it what happened through `State::goals_hear` | `state/goals.rs`: who may change the words `words_rule`; numbers and marks `state/goals/marks.rs` |
| Proposals | work an agent proposes, whether it is taken, and what came of it (#2823). `proposal` writes them, off in this release | `WorkProposalState::next` (`state/proposals.rs`) |
| Who decides | the rows of who decides what, and the rules a question is the operator's by (#2823) | `decide::rows`, `decide::answers` (who, with `[decide]` and the person's yes), `decide::chat_may_close`, `decide::taken` (the closed list of `ask --rule`, #2725) (`decide.rs`); `agents/asks-the-person.md` is held to the rows by a test |
| Model by role | a role, its class and the profiles of a class (#2823) | `FleetConfig::models`, `of_class`, `same_class` (`fleet_config/roles.rs`); `spawn::decide` picks |
| Decisions | which answers and notes are decisions, and which holds. Read off the log, never kept in `State` | `decisions::Book::holds` (`state/decisions.rs`); the search by words `decisions/search.rs` |
| Coordinator's seat | where the coordinator sits when not in the host's multiplexer, whether the fleet may start one itself, and whether a shell is its chat's: no pane mark, and the seated thread's id (#2227) | `seat::read`, `seat::may_start_coordinator`, `seat::coordinator_chat`; the chat's settings: `chat_folder`; what is sent into it: `host/delivery/seat.rs` over `mux/joined.rs` |
| Tells | a message until it is read | `state/mail.rs` in the fold, `tell.rs` on the host; one to or from another hub also `state/peers.rs`; a question between agents until it is answered `state/owed.rs`, its reminders `State::owed_reminders`; the tables of both `state/chase.rs` (`TellPhase::next`, `Chase::next`) |
| Tokens | what a task or an agent spent; a total only grows | `state/tokens.rs` in the fold, `tokens.rs` on the host |
| Lead load | what waits on a lead, when a reply settles it, when a lead is over its limits | `state/load.rs` in the fold, `lead_advice.rs` |
| Where a goal stands | the one reason a goal moves or does not, for the goals page (#2576, #2918) | `goal_stands::goal_stands`; why an agent rests it asks of `idle_work::rest`, what waits for the operator is counted as `goal_waits_for_operator` counts it |
| Agents at rest | why an agent that does not work rests, which work has no agent, and when a lead or the coordinator is told of both (#2576) | `idle_work::rest`, `idle_work::Work`; what the quota carries `quota_pace::Pace`; the open issues `issue_list::List` |
| Work that did not reach its end | whether a piece of work somebody began got to main, and when its lead and the coordinator are told that it did not (#3172); a derived answer, never stored | `work_path::Facts::stage`; how a pull request ended `issue_list::List`; what a task waits for `State::why_blocked` |
| Order of the queues | who goes next of what waits, for the heavy queue, the spawn queue, a batch merge and offers | `priority::key`, `priority::places` (the order of goals and tasks itself: `State::in_order`) |
| Phones | who may connect as a phone: the hub's key, the paired devices, the open code | `Phones::admit`, `is_paired` (`hub/phones/store.rs`) |
| Platform | how one operating system answers; not every question stands there yet (`tests/platform_names.txt` counts the rest) | the functions of `platform.rs`, `FACTS` |
| Agent programs | what is true of one program; not every answer stands there yet (`tests/program_names.txt` counts the rest) | `Program::of`, `Program::of_process`; a key's provider: `provider::of` |
| Processes | what may be stopped | `proof.rs` |
| Forge | whether a repository is on GitHub, and so whether `gh` is asked | `forge::for_proof` before a delete, `forge::to_ask` otherwise; every `gh` command is made by `github::command` (`src/forge/github.rs`) |
| Since when | since when this machine has a fleet, and whether a thing is older; one file for every instance (#2968). What is older no cleanup removes and no stop signals; `tests/before_fleet.txt` counts the places that must ask | `Line::older` (`since.rs`), asked through `sweep::before_fleet`, `sweep::folder_before_fleet` and `scan::before_fleet` |
| Since when a project is connected | since when each project is, for every instance, and so what was in it before (#2968). A tree with a birth record, and a program in it, goes by the computer's time alone | `List::age` (`connected_since.rs`), asked through `sweep::before_fleet` and `scan::before_fleet`; noted by `connected::noted`, which `Host::ground` asks first |
| Whose worktree | whether a worktree is the fleet's to act on by itself: of a connected repository, or made by the fleet or its agent (#3060). A bare mark is no proof | `Ground::keeps` (`connected.rs`), asked through `Host::ground` and `Host::not_ours`; the list is `connected::list`; `Ground::here` for a retire, which has no host at hand (#3065) |
| A person's yes to old worktrees | which trees from before the fleet the person let go, on the card about them (#2968) | `said` (`old_trees.rs`), asked by the host's own removal, `leftovers::old`, and by nothing else; `retire::needs_yes` refuses every agent |
| A person's "keep" | which worktrees nobody owns the person kept, on the card about them, in any instance on this machine (#3301). A later word of a person about that very tree ends it | `worktree::kept_by_answer` over `leftovers::kept`, asked by every pass that removes such a tree (the idle one, temporary trees, temporary folders, scratchpads) and by `dev clean` |
| Disk sweep | what goes and who hears of what stays; a reason to keep is made with its class (`sweep::Class`); only the words of a repository's own `retire` script are classed by their text (`Keep::hook_said`) | `sweep::Keep`, `sweep::select_told` |

## One word, several meanings

Name the meaning when the context does not.

| Word | Means |
|---|---|
| gone | an agent down for 10 min (`GONE_AFTER`: tells, the merge gate); down for 1 h (`Life::Gone`); a tree missing from disk (`Tree::Gone`); a review nobody can post any more (`ReviewState::Gone`) |
| session | the multiplexer's session, in an agent id; one `agent.up` (`Agent.session`); the program's own conversation (`context_session`) |
| claim | a spawn that holds a tree until its agent is up; a `tree.claim` event, which proves nothing; a retire's hold on the tree it removes; taking a task |
| keep | a tree or file the sweep leaves, and why (`sweep::Keep`); a person's `keep` file or directory; `agent-fleet keep`, which spares a process |
| scratch host | for `kill`, a host whose database is in the caller's own worktree or fleet scratch dir (`kill::own_hidden_host`): it says whose the host is, so `/tmp` does not count. Not the same as a host whose data dir is disposable space, where `/tmp` counts and a worktree does not (`scratch_host::disposable`, #1559) |
| hold, holder | a lead's CHANGES; who has a lock; an agent, or a process, in a tree |
| confirmed | a goal's lead works to a version (`goal.confirmed`); a host saw a detached group's leader alive |
| knows an agent | `State::knows_agent` is false while the agent boots; `worktree::knows` is true |
| implementer, author | the implementer is the worker whose READY bound the PR; a PR a lead wrote has an author and no implementer |
