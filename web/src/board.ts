import type {AtRest} from './atRest.ts';
import type {PeerLink, PeerTell} from './across.ts';
import type {HeavyQueue} from './fleet.ts';
import type {OnBoard} from './tokens.ts';
import {hasGoals, type GivenGoal, type GoalsBoard} from './goals.ts';
import type {Item} from './inbox.ts';
import type {TaskWait} from './waits.ts';

/** The parts of the hub's `/board` answer the page reads. */
export type Task = {phase?: {kind: string; outcome?: string; sub?: string}; state?: string};
export type Finding = {kind: string; subject: string; detail: string};
export type Board = {
  state: {
    episodes?: Record<string, {cause?: string; detail?: string; program?: {cause: string; since?: string; detail?: string}}>;
    asks?: Record<string, {by?: string; since?: string; task?: string | null; question: string; addressee?: string | null}>;
    roles?: Record<string, {level?: string; lead?: string | null; domain?: string | null}>;
    spawns?: Record<string, {adopted?: boolean; request: {agent: string}}>;
    blockers?: Record<string, {task?: string | null; what: string}>;
    gates?: Record<string, unknown>;
    agents: Record<string, unknown>;
    /** Agent programs the fleet did not start, keyed `<host>:<pid>`; an older hub sends none when empty. */
    unmanaged?: Record<string, {host: string; pid: number; program: string; cwd?: string | null; since: string; started?: string | null}>;
    tasks: Record<string, Task>;
    worktrees: Record<string, {state: {host: string; repo: string; branch?: string | null}}>;
    resources: Record<string, {holder?: unknown}>;
    mail: Record<string, {mail: {state: string}}>;
    /** Messages to and from another fleet (#2570); an older hub sends none. */
    peer_tells?: Record<string, PeerTell>;
    hosts: Record<string, unknown>;
    /** What an empty board has done of its first steps (#1899); an older hub sends none. */
    first_steps?: {machine: boolean; repository: boolean; coordinator: boolean; agent: boolean};
  };
  findings: Finding[];
  /** The other hubs: those `peer_tells` are with and those linked. */
  peers?: PeerLink[];
  inbox?: Item[];
  /** The goals (#2130), empty or not; a hub older than goals sends none. */
  goals?: GoalsBoard;
  /** The task field: who would get a task now, and the newest ones sent from the board (#1496). */
  given?: {/** The hub takes words about a task and under a report (#3251); an older one sends none. */ says?: boolean; /** Goals are asked about here (#3035): Start new offers to skip it. */ stages?: boolean; coordinator: string | null; sent: Given[]; older?: Given[]; repos?: Served[]; chats?: Chats};
  /** `[hub] pane_message_field`: a computer has a message field under a pane's terminal (#2093). */
  pane_message_field?: boolean;
  images?: Record<string, string[]>;
  worktree_of?: Record<string, string>;
  /** Whom each waiting task waits for (#3241); a hub from before sends none. */
  waits?: Record<string, TaskWait>;
  /** The coordinator or domain lead each other agent stands under (#1718). */
  under?: Record<string, string>;
  /** Each agent's program and model in words (#3258); a hub from before sends none. */
  running_on?: Record<string, string>;
  /** Each machine's heavy queue (#2598); a hub from before sends none. */
  heavy?: HeavyQueue[];
  /** Why each agent at rest rests, and the work nobody has (#2576); a hub from before sends none. */
  rest?: AtRest;
  tokens?: OnBoard;
  /** How many tasks the hub has and how many it sent: `/board?all=1` sends them all. */
  task_window?: {total: number; shipped: number; /** `1`: of the finished tasks of 7 days, only those of a day are here. */ ended_days?: number};
};

/** Whether the fleet has more than one machine, so that a line says which. */
export const hasHosts = ({state}: Board) => Object.keys(state.hosts ?? {}).length > 1;

/** `late`: not rung for as long as `doctor` waits before it says so. `dead`: handed back unread. */
export type Given = {
  id: string;
  press: string;
  text: string;
  since: string;
  state: 'sent' | 'late' | 'delivered' | 'read' | 'dead';
  /** What came of it (#1535); absent from an older hub, null for a task it did not follow. */
  outcome?: 'unlinked' | 'working' | 'done' | 'failed' | 'answered' | null;
  /** The coordinator's words on a task that needed no work (#1902). */
  answer?: string | null;
  /** The card its report speaks of (#3251). */
  card?: ReportCard;
  agents?: Started[];
  /** The goal it came to (#2130). */
  goal?: GivenGoal;
};

/** A question a report names or came with. With no `answer` it is open, where `open` says so; else it was withdrawn. */
export type ReportCard = {id: string; question: string; answer?: string; at?: string; open?: boolean};

/** Work handed in from a chat (#2192); absent from an older hub. `tasks`: open ones first. */
export type Chats = {tasks: ChatTask[]; answered: ChatAnswer[]};
/** `words`: the first line of the person's. `report`: what the coordinator said of the end. */
export type ChatTask = {id: string; words: string; repo: string; since: string; state: Given['state']; outcome: NonNullable<Given['outcome']>; report: string | null; card?: ReportCard; agents: Started[]};
/** A question a chat closed with the person's words, listed for a day. */
export type ChatAnswer = {ask: string; question: string; answer: string; chat: string; again: boolean};

/** A repository a host serves (#1902): the agent on its scripts, else the press of the task that waits for one. */
export type Served = {repo: string; hosts: string[]; agent: string | null; waits: string | null; has?: boolean};

/** An agent started for a task sent from the board; `state` is null for one that is not up. */
export type Started = {id: string; by: string; host: string | null; state: string | null; tasks: {id: string; title: string; state: string}[]};

export const TERMINAL = ['completed', 'failed', 'canceled'];

/** Task ownership is one nested phase; a state written by an older hub has a flat `state`. */
export function taskState({phase, state}: Task): string | undefined {
  if (!phase) return state;
  if (phase.kind === 'queued') return 'submitted';
  return phase.kind === 'finished' ? phase.outcome : phase.sub;
}

/** The number beside Inbox, the one tab that has one. With goals the hub counts it: every
 * question, and what else waits on them (`goals.ts`). */
export const inboxCount = ({inbox, goals}: Board): number => (goals && hasGoals(goals) ? goals.inbox : undefined) ?? (inbox ?? []).filter(item => !item.answer && !item.isKept).length;

export function age(ms: number): string {
  const s = Math.max(0, Math.round(ms / 1000));
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  if (s < 86400) return `${Math.floor(s / 3600)}h ${String(Math.floor((s % 3600) / 60)).padStart(2, '0')}m`;
  return `${Math.floor(s / 86400)}d`;
}
