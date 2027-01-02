// Goals (#2130): what the hub sends the page, and what the page sends back. No DOM here.
// Counts, waits, marks and "not looked at" mean what `src/state/goals/marks.rs` means by them.
// An optional field or block that is absent draws as nothing: the hub fills them one by one.
// What `src/state/goals*` does not keep needs no new event: its source is said at the field.
// The hub counts and decides: states of tasks, waits, "does not move", "gone", order, who may
// change the words, which decision holds. The page draws it and works none of it out again.
// Times are RFC 3339 on the hub's clock.

// ---- With the board: `board.goals`. A hub that sends none is older than goals. ----

export type GoalsBoard = {
  /** The hub's words on why the decisions cannot be read; absent else, also while they are being read. */
  decisionsFailed?: string;
  /** Open, proposed and closing goals, in the order of "By project": in a project first all that
   *  waits for the person, then the proposed, then the rest. */
  rows: GoalRow[];
  /** How many of them move, wait for the person or are stuck; absent from an older hub. */
  sums?: {goals: number; moving: number; waiting: number; stuck: number; paused?: number};
  /** In the order of the page's sections. */
  projects: GoalProject[];
  /** Their names as the order of projects stands. Absent from an older hub. */
  order?: string[];
  /** "By lead", in order: goals with nobody (no `lead`, or a gone one), then the leads. Every
   *  id of `rows` stands in exactly one group: that view draws the groups and nothing else. */
  byLead: {lead?: Lead; goals: string[]; noGoalSince?: string}[];
  /** Who a goal can be given to: the leads that are up, as agent ids. */
  leads: string[];
  /** The line under the title. */
  /** `goals` are the accepted ones; `proposed` are beside them, "12 goals and 2 proposed", and in
   *  neither `waits` nor `nobody`. */
  counts: {goals: number; proposed?: number; waits: number; still: number; nobody: number};
  /** The Inbox's red number: every question, and what else waits for the person on goals. */
  inbox: number;
  /** "Goals that wait for you". Questions are not here: they are the Inbox's cards. */
  waiting: InboxWait[];
  /** "New goals, written by a lead". */
  fresh: {id: string; project: string; text: string; known?: string; version: number; by: string; at: string; /** The project lead's check of these words. */ checked?: {by: string; words?: string}}[];
  /** Questions the coordinator was reminded of and has not answered, the oldest first. */
  unanswered?: {id: string; by: string; to: string; question: string; since: string}[];
  /** The work agents propose that waits, outside the Inbox's number: the newest three and how
   *  many more each project has. Absent from an older hub. */
  suggested?: {newest: {name: string; project: string; text: string; gain?: string; cost?: string; by: string; at: string}[]; more?: {project: string; n: number}[]};
  /** The proposed goals, newest first: a card each. Absent from an older hub. */
  proposed?: GoalsBoard['fresh'];
  /** "In order"; absent from an older hub. */
  inOrder?: GoalsOrder;
  /** The hub shows and writes what is new of #2823: "Map" shows. */
  writes?: boolean;
  /** "What you told your leads": the ones the person has not seen, newest first. */
  noted: Note[];
  /** How many "All notes" lists. */
  notedAll: number;
};

export type GoalName = {id: string; text: string};
/** What an agent wrote down as said by the person. */
export type Note = {
  id: string;
  words: string;
  project: string;
  goal?: GoalName;
  by: string;
  said: 'chat' | 'start';
  at: string;
  question?: string;
  task?: {id: string; title?: string; url?: string};
  /** The strike that stands, which "Undo" names. */
  struck?: string;
  /** Holds from now on; `false`: said of one case; absent: not said. */
  standing?: boolean;
  canUndo: boolean;
};
/** `GET /board/goals/notes`. */
export type Notes = {notes: Note[]};
/** From the agent's presence. `gone` decides: the name grey, the tag, nobody answers. `goneSince`
 *  only adds how long, and a lead can be gone with no known date. */
export type Lead = {agent: string; gone?: true; goneSince?: string};
/** The state mark beside a goal. */
export type GoalMark = 'asking' | 'working' | 'stuck' | 'idle' | 'none';

/** A goal's tasks by the part of its bar each is in (#2576). */
export type Way = {done: number; working: number; yours: number; held: number; todo: number};
/** Why a goal moves or does not, in the hub's words. */
export type Holds = {line: 'moves' | 'operator' | 'stuck' | 'paused'; text: string; since?: string; /** When what holds it ends: said here, in the reader's zone. */ until?: string; /** Said after `since`. */ rest?: string};

export type GoalRow = {
  way?: Way;
  /** Absent: the goal is only proposed. */
  holds?: Holds;
  /** `goal:<slug>` */
  id: string;
  project: string;
  text: string;
  /** Of the words; absent from an older hub. */
  version?: number;
  /** When the coordinator was asked for a lead, while it has none. */
  askedAt?: string;
  mark: GoalMark;
  /** Absent: nobody yet. */
  lead?: Lead;
  /** "works to version 2, version 3 is current": the confirmed and the current. A lead that
   *  changed its own words is confirmed at the new one, so it has none. */
  behind?: {works: number; current: number};
  /** "4 tasks not looked at since version 2". The line shows only where `behind` is not. */
  notLooked?: {tasks: number; since: number};
  /** `ask`: the cell says "Close it?" or "Change it?" in place of the number, "Start it?" beside
   *  it. A proposed goal adds nothing itself, but an operator's question of one of its tasks
   *  counts as anywhere: `{n: 1, ask: 'accept'}`; with none, `n` is 0.
   *  `accept` is a proposed goal and only that: it draws with a mark and a tag of its own, and
   *  it is in neither `counts.waits` nor `inbox`, as nothing stands still. */
  waits?: {n: number; ask?: 'accept' | 'close' | 'change'};
  /** "Not a goal" was pressed and the hub still holds it: nothing is written, Undo works. */
  notAGoal?: {held: string; until: string};
  tasks: {done: number; all: number; blocked: number};
  moved: string;
  /** Days without a move, only for a goal that does not move: counted from `Goal.moved`. */
  stillDays?: number;
};

/** The goals as the queues take them; the page sorts nothing. */
export type GoalsOrder = {goals: OrderedGoal[]; /** What waits outside the fleet, over all goals and work with none. */ outside?: SameWaits[]};

/** A task an agent has. `shared`: the agent is at work, on this or another of its `of`. */
export type Work = {id: string; title: string; does: 'works' | 'shared' | 'asks' | 'handed' | 'rests' | 'nobody'; agent?: string; of?: number};
/** A task that waits. */
export type Wait = {
  id: string;
  title: string;
  /** Only in `outside`; absent for work with no goal. */
  goal?: string;
  /** The title of the task before it. */
  after?: string;
  since?: string;
  /** When it ends, or is looked at again. */
  until?: string;
  /** That time is over, and it still waits. */
  past?: true;
  /** Its end in an agent's words. */
  ends?: string;
  /** Who looks again then. */
  looks?: string;
};
/** Tasks that wait for the same, the longest wait first. `time`: for a time alone. */
export type SameWaits = {kind: 'task' | 'who' | 'not-said' | 'failed' | 'outside' | 'time'; who?: string; tasks: Wait[]};

export type OrderedGoal = {
  id: string;
  project: string;
  text: string;
  lead?: Lead;
  /** The person placed it. */
  person?: true;
  /** An arrow can take it past the goal beside it. */
  up?: true;
  down?: true;
  /** Short, for its head. Absent from an older hub, as is all down to `own`. */
  name?: string;
  /** Where it stands beside what waits for the person. */
  beside?: Holds;
  /** What waits for the person with no card of its own, a task each. The row's `way` has them as
   *  `held`, and its `holds` may say one of them: only "In order" says whose they are. */
  steps?: string[];
  work?: Work[];
  /** What waits for our own work. */
  own?: SameWaits[];
  /** Under way (`working`) and blocked: only for an older hub's order. */
  begun: GoalTask[];
  /** What nobody has begun, in its order. */
  free: (GoalTask & {person?: true})[];
  /** The lead whose next task is the first of `free`. */
  next?: string;
};

export type GoalProject = {
  name: string;
  /** Who is named to lead it, above the leads of its goals. */
  lead?: Lead;
  /** Its Rules screen answers. */
  rules?: true;
  /** `made` is absent while the hub still reads its decision book: draw no number. */
  decisions: {open: number; made?: number};
  noGoal: {open: number; working: number};
  reached: number;
  /** Absent from an older hub. */
  dropped?: number;
  /** The proposals of work nobody has decided on; absent where there is none. */
  proposals?: number;
};

/** Whether the fleet ever had a goal that still shows: open, proposed or ended. */
export const hasGoals = (goals: GoalsBoard) => goals.rows.length > 0 || goals.projects.some(p => p.reached + (p.dropped ?? 0) > 0);

export type InboxWait = {goal: GoalName} & (
  | {kind: 'close' | 'change'; by: string}
  /** A wait on the operator (`goal.wait_added`), with or without a pull request. */
  | {kind: 'wait'; what: string; pr?: Pull; since: string}
);

export type Pull = {number: number; url: string; /** "checks pass, ready to merge once you choose" */ says?: string};

// ---- Asked when a page is opened, and again every few seconds while it is shown. ----

/** GET. Every `id` and `project` goes as a query value. */
export const GOAL_PATHS = {
  goal: (id: string) => `/board/goals/goal?id=${encodeURIComponent(id)}`,
  history: (id: string) => `/board/goals/history?id=${encodeURIComponent(id)}`,
  decisions: (project: string) => `/board/goals/decisions?project=${encodeURIComponent(project)}`,
  /** "23 more questions were answered by leads": asked only on "Show them". */
  byLeads: (project: string) => `/board/goals/decisions?project=${encodeURIComponent(project)}&who=leads`,
  notes: '/board/goals/notes',
  rules: (project: string) => `/board/goals/rules?project=${encodeURIComponent(project)}`,
  noGoal: (project: string) => `/board/goals/none?project=${encodeURIComponent(project)}`,
  reached: (project: string) => `/board/goals/reached?project=${encodeURIComponent(project)}`,
  proposals: (project: string) => `/board/goals/proposals?project=${encodeURIComponent(project)}`,
} as const;

/** A run of words; `gone` is crossed out, `new` is bold and underlined. The page puts a space
 *  between two runs, so a run has none at its ends. */
export type Run = {text: string; mark?: 'gone' | 'new'};
/** A field before and after; absent where it says "not changed". */
export type Compare = {text?: {was: Run[]; now: Run[]}; known?: {was: Run[]; now: Run[]}};
export type Words = {version: number; text: string; known?: string};

export type Question = {q: number; title: string; text: string; options?: string[]; recommended: string[]; several?: boolean; /** What the lead looked up. */ facts?: string};
/** One of: the recommendation, or what was picked and written. */
export type RoundAnswer = {q: number; picked?: string[]; words?: string; as_recommended?: boolean};
export type Round = {id: string; number: number; questions: Question[]; answers?: {answer: RoundAnswer; via: string; by: string; at: string}[]};
export type Summary = {id: string; means: string; reached_when: string; form: string; not_wanted: string; risks: string};
export type Stage =
  | {stage: 'placed' | 'understood' | 'design' | 'architecture' | 'breakdown' | 'work'}
  | {stage: 'interview'; round?: Round}
  | ({stage: 'summary'} & Summary);
export type Course = {state: 'active'; at: Stage} | {state: 'paused'; at: Stage; by: string; why: string; ends: string; since?: string; until?: string};

export type GoalPage = {
  decisionsFailed?: string;
  id: string;
  project: string;
  phase: 'proposed' | 'open' | 'closing' | 'reached' | 'dropped';
  /** Of an ended one; absent from an older hub, and for one ended before it was kept. */
  ended?: EndedBy;
  /** Every `by` of this file is `you` or an agent id. */
  /** `accepted`: from the log. */
  words: Words & {by: string; at: string; /** "you said yes" */ accepted?: boolean; /** "not accepted by you yet", with Accept. */ canAccept?: boolean};
  /** Whether "History" shows. From the log, as the history is. */
  versions: number;
  waits: number;
  /** The goal's stages (#3035); absent: it has none, and from an older hub. */
  course?: Course;
  /** The page offers to move them; absent: the release does not write stages. */
  stages?: boolean;
  /** Open questions, by the id of their Inbox card, and what each holds up. */
  asks: {id: string; holds?: {title: string; url?: string; ref?: string; pr?: Pull; /** Absent from an older hub. */ task?: string}}[];
  /** `left` is the goal's open tasks as the hub counts them; `why`, the text the lead wrote in
   *  the proposal's `left`. */
  closing?: {proposal: string; by: string; version: number; at: string; reached: string[]; left: {title: string; url?: string; ref?: string}[]; why?: string};
  change?: {proposal: string; by: string; at: string; why: string; on: number; diff: Compare};
  /** The waits on the operator: "Look at PR #221". `agentGone`: from the pull request's implementer. */
  forYou: {id: string; what: string; pr?: Pull; since: string; agentGone?: boolean}[];
  lead?: Lead;
  /** The yellow lines of the lead's card; absent when there is nothing to say. `works` is the
   *  version the lead has confirmed, the current one too; absent only when it has confirmed none.
   *  `toldAt` is the time of the tell to it, from the log; absent when none is found. */
  behind?: {works?: number; newIn?: {was: string; now: string}[]; toldAt?: string; notLooked: number};
  said?: {text: string; at: string; /** Who said it; absent from an older hub. */ by?: string};
  counts: {done: number; all: number; working: number; blocked: number; todo: number; moved: string; stillDays?: number};
  /** `followed` is false when the goal has no lead or a gone one. */
  others: {id: string; what: string; on: string; since: string; followed?: boolean}[];
  /** Grouped and ordered by the hub. */
  tasks: GoalTask[];
  /** The goal's own links, the first added first; absent when it has none. */
  links?: {url: string; title?: string; role?: 'source' | 'related'}[];
  /** Its way, one step each; absent or empty where there is none to draw. */
  steps?: {is: 'proposed' | 'checked' | 'yes' | 'open' | 'close'; mark: 'done' | 'now' | 'later'; by?: string; at?: string}[];
  projectLead?: Lead;
  /** The project's repository is connected on the hub: there is a Rules screen. */
  rules?: true;
  /** Open questions of the goal's tasks that an agent answers. */
  between?: {id: string; question: string; by: string; to: string; since: string; /** The coordinator has it now. */ escalated?: true; /** And `to` is up: it did not answer in time. */ silent?: true; /** Of the reminder to `to`: read when, or delivered only. */ reminder?: {read?: string}}[];
  /** The ones an agent answered, the newest first. */
  decided?: {id: string; words: string; by: string; at: string; why?: string; /** The lead's row it was decided by. */ rule?: string; /** "This was mine to decide" would take. */ claimable?: boolean; /** When the person said it was theirs to decide. */ claimedAt?: string; /** What they said it should be. */ claimedWords?: string; /** Who was told. */ told?: string[]}[];
  /** The hub writes something new of #2823: "Add a link" and "This was mine to decide" show. */
  writes?: boolean;
  /** The newest three, and how many there are. From the log, as every `Decision`. Both absent
   *  while the hub still reads its decision book. */
  decisions?: Decision[];
  decisionsAll?: number;
};

export type GoalTask = {
  id: string;
  kind: 'blocked' | 'working' | 'todo' | 'done';
  title: string;
  since: string;
  url?: string;
  ref?: string;
  pr?: Pull;
  why?: string;
  notLooked?: boolean;
  /** `does`: "writes the code". The mark and time are the agent's, from the board. */
  agents?: {agent: string; does: string}[];
};

/** From the log. */
export type History = {
  text: string;
  /** Newest first; the first is current. */
  versions: (Words & {
    how: 'written' | 'changed';
    by: string;
    at: string;
    /** "you said yes" */
    accepted?: boolean;
    why?: string;
    done: number;
    /** Against the version before; absent for the first. */
    diff?: Compare;
    /** "Take this one again": current to this one. Absent on the current and where the words are the same. */
    again?: Compare;
  })[];
};

export type Decision = {
  id: string;
  /** Absent: "No question was asked". */
  question?: string;
  words: string;
  /** Written down by an agent; absent: the person's press on a card. */
  noted?: {by: string; said: 'chat' | 'start'};
  /** A lead's answer to its team (`who=leads`): the agent id. */
  answeredBy?: string;
  at: string;
  /** Only when it is not the goal's current version. */
  version?: number;
  changes?: {at: string; question?: string; words: string};
  /** The words this note corrected, one press away. */
  was?: string;
  struck?: {id: string; at: string};
  canStrike?: boolean;
  canUndo?: boolean;
};

export type Decisions = {
  project: string;
  /** "written down from 24 Dec 2026"; absent: no chat decision yet. */
  chatSince?: string;
  counts: {open: number; made: number; struck: number};
  /** Inbox cards, and goals that ask to be closed or changed. */
  open: ({ask: string} | {goal: GoalName; kind: 'close' | 'change'})[];
  /** By goal; no `goal`: for the whole project. */
  groups: {goal?: GoalName & {reached?: boolean}; decisions: Decision[]}[];
  comments: (Decision & {markedBy: string})[];
  byLeads: number;
};

export type NoGoal = {
  tasks: GoalTask[];
  /** The goals a task can be put under, by project. */
  goals: (GoalName & {project: string})[];
};

/** Who ended a goal: `you` or an agent id, and the person's words it was ended on (#3306). */
export type EndedBy = {by: string; words?: string};

/** GET `reached`: the rows that fold under "2 goals reached". */
export type Reached = {goals: (GoalName & {outcome: 'reached' | 'dropped'; at: string; lead?: string; ended?: EndedBy})[]};

/** What became of a text sent with Start new: one more field of `board.given.sent`. */
export type GivenGoal = GoalName & {project: string; isNew: boolean; version: number; known?: string};

// ---- A press: POST /board/goals, one body, taken once by its `press`. ----
// reword: a missing `known` stays as it is, an empty one takes it away. Each field is counted
// against `MAX_CHARS`.

/** `over_goal_limit` of `src/event.rs`, in characters; its `reached` is 10 lines of 200. */
export const MAX_CHARS = {text: 500, known: 500, why: 500, what: 500, left: 500, words: 500, said: 300, name: 100} as const;

/** 200. `said` 'coordinator': "The coordinator was asked", after a give without a lead. */
/** `held` and `until` answer a press with `hold`: the hub writes it at `until`, unless it is
 *  taken back first. */
export type GoalDone = {now: string; duplicate?: boolean; said?: 'coordinator'; held?: string;
  /** Of a strike: the id "Undo" names. */
  strike?: string; until?: string;
  /** Of a start or its undo: the goal; of a start, its words. */
  goal?: string;
  text?: string;
  /** The proposal was started before this press: nothing was written. */
  already?: boolean;
  /** Of a press on a decision, or of `tell`: whom the hub told. */
  told?: string[]};

export type GoalPress = {press: string} & (
  | {do: 'accept'; goal: string; version: number}
  /** `accept`: on a proposed goal, the new words and the yes in one press. */
  | {do: 'reword'; goal: string; on: number; text: string; known?: string; why?: string; accept?: true}
  | {do: 'again'; goal: string; on: number; version: number}
  | {do: 'change-yes'; goal: string; proposal: string}
  | {do: 'change-no'; goal: string; proposal: string; words?: string}
  /** No `lead`: the coordinator chooses. */
  | {do: 'give'; goal: string; lead?: string}
  | {do: 'move'; goal: string; project: string}
  /** Answers to the open round (#3035). */
  | {do: 'round'; goal: string; round: string; answers: RoundAnswer[]; via: 'board' | 'phone'}
  | {do: 'understood'; goal: string; summary: string}
  | {do: 'not-understood'; goal: string; summary: string; words: string; via: 'board' | 'phone'}
  | {do: 'stages'; goal: string; act: 'interview' | 'skip' | 'pause' | 'resume'; why?: string; ends?: string; until?: string}
  /** "Who leads": no `lead` is "Nobody". */
  | {do: 'lead'; project: string; lead?: string}
  /** An arrow of "In order": the goal or the task goes past `past`, drawn beside it. */
  | {do: 'place'; goal?: string; task?: string; up?: true; past: string}
  /** "Order of projects", every name of `order`, as the window left them. */
  | {do: 'order'; projects: string[]}
  /** "Add a link"; `source`: where the goal comes from. */
  | {do: 'link'; goal: string; url: string; title?: string; source?: true}
  /** "Start it as a goal" (`accept`, with the words as the person left them) and "No". */
  | {do: 'proposal'; proposal: string; accept: boolean; text?: string; known?: string}
  /** "Undo" of a start, while no lead has the goal. */
  | {do: 'unstart'; proposal: string}
  /** `hold` with `dropped`: "Not a goal", on a proposed one. The hub keeps it for Undo, as an
   *  answer (#1269), and the goal stays proposed until then. */
  | {do: 'close'; goal: string; outcome: 'reached' | 'dropped'; proposal?: string; hold?: boolean}
  /** Undo of a held press. 409: written already. */
  | {do: 'take-back'; goal: string; held: string}
  | {do: 'not-yet'; goal: string; proposal: string; words: string}
  | {do: 'reopen'; goal: string}
  | {do: 'strike'; note: string}
  | {do: 'undo'; strike: string}
  | {do: 'seen'; notes: string[]}
  /** What is right in place of a struck note. */
  | {do: 'tell'; note: string; words: string}
  | {do: 'is-decision'; answer: string}
  /** "This was mine to decide", on a question a lead answered. */
  | {do: 'claim'; ask: string; /** None: leave it, but ask next time. */ words?: string}
  /** "Put under a goal"; no `goal`: take it off. */
  | {do: 'task'; task: string; goal?: string}
  /** "Move" under a sent text. */
  | {do: 'given'; given: string; to: {goal: string} | {new: string} | 'none'}
);

/** 409: `error` says why (a moved "New goal" with tasks or changed words names what is under it); `newest` are the words as they are now, where the press stood on older ones. */
export type GoalRefusal = {error: string; now: string; newest?: Words};

/** `GET /board/goals/proposals`: those that wait first, then the decided ones, newest first. */
export type Proposals = {
  project: string;
  /** `says`: why it was declined, or what came of it. */
  /** `goal`: the one it was started as. */
  proposals: {name: string; text: string; gain?: string; cost?: string; by: string; at: string; state: 'made' | 'accepted' | 'declined' | 'ended'; says?: string; goal?: string}[];
  writes?: boolean;
};

/** A pull request a Save opened, while the hub has something to say of it. */
export type Waits = {
  number: number;
  url: string;
  /** What the Save asked for: a mode's word, or `you` or `lead`. */
  value: string;
  /** `moved`: its head is no longer the one of the yes. */
  is: 'open' | 'moved' | 'closed' | 'merged';
  /** The person merges it: the fleet does not. */
  mine?: boolean;
  /** A stricter mode, which holds on the fleet's computer already. */
  holds?: boolean;
};

/** `GET /board/goals/rules`. */
export type Rules = {
  project: string;
  /** `[merge] mode`; absent where none is set. */
  mode?: {word: 'ask' | 'visible' | 'leads' | 'never'; from: 'repository' | 'yours'};
  /** The repository's own mode, looser than yours, so not taken. */
  asked?: 'ask' | 'visible' | 'leads' | 'never';
  /** What the merge mode's Save opened. */
  waits?: Waits;
  /** `key`: what its Save writes; absent where nobody can change the row. */
  rows: {decision: string; key?: string; who: string; source: 'Built in' | 'Default' | 'Your settings' | 'Repository' | 'Repository, waits for your yes'; elsewhere?: string; noPull?: boolean; waits?: Waits}[];
  /** Absent without `[classes]` on the hub's machine. */
  /** `key`: as `[roles]` writes the role; absent where it has no class to set. */
  models?: {role: string; model: string; key?: string; repo?: {file: string; link?: string}}[];
  /** What a role can be set to. */
  choices?: {class: string; model: string}[];
  writes: boolean;
  /** Who is named to lead the project. */
  projectLead?: Lead;
};

/** "Allow it" and "Keep mine": `mode` is written for this repository. `null`: done. */
export function postRule(token: string, project: string, mode: string, save?: true): Promise<string | null> {
  // Save pushes a branch and opens a pull request: the hub gives that five minutes.
  return postSetting(token, save ? '/board/goals/rules/save' : '/board/goals/rules', {project, mode}, save ? 310_000 : 30_000);
}

/** A row's window's "Save": a pull request, as the merge mode's Save. `null`: done. */
export const postWho = (token: string, project: string, key: string, who: 'you' | 'lead', unkeep = false) => postSetting(token, '/board/goals/rules/save', {project, key, who, ...(unkeep && {unkeep})}, 310_000);

/** The models window's "Save": the class of each role that changed. `null`: done. */
export const postModels = (token: string, project: string, roles: Record<string, string>) => postSetting(token, '/board/goals/rules/models', {project, roles}, 30_000);

async function postSetting(token: string, path: string, body: object, within: number): Promise<string | null> {
  let reply: Response;
  try {
    reply = await fetch(path, {
      method: 'POST',
      headers: {Authorization: `Bearer ${token}`, 'Content-Type': 'application/json'},
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(within),
    });
  } catch {
    return 'The hub did not answer.';
  }
  if (reply.ok) return null;
  const said = (await reply.json().catch(() => null)) as {error?: string} | null;
  return said?.error ?? `The hub did not save it (${reply.status}).`;
}
