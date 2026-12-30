import {waitsHere, type PeerLink, type PeerTell} from './across.ts';
import type {HeavyQueue} from './fleet.ts';
import type {OnBoard} from './tokens.ts';
import type {Tab} from './address.ts';
import {hasGoals, type GivenGoal, type GoalsBoard} from './goals.ts';
import type {Item} from './inbox.ts';
import {kanbanCards, type Fleet} from './kanban.ts';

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
  given?: {coordinator: string | null; sent: Given[]; older?: Given[]; repos?: Served[]; chats?: Chats};
  /** `[hub] pane_message_field`: a computer has a message field under a pane's terminal (#2093). */
  pane_message_field?: boolean;
  images?: Record<string, string[]>;
  worktree_of?: Record<string, string>;
  /** The coordinator or domain lead each other agent stands under (#1718). */
  under?: Record<string, string>;
  /** Each machine's heavy queue (#2598); a hub from before sends none. */
  heavy?: HeavyQueue[];
  tokens?: OnBoard;
  /** How many tasks the hub has and how many it sent: `/board?all=1` sends them all. */
  task_window?: {total: number; shipped: number};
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
  agents?: Started[];
  /** The goal it came to (#2130). */
  goal?: GivenGoal;
};

/** Work handed in from a chat (#2192); absent from an older hub. `tasks`: open ones first. */
export type Chats = {tasks: ChatTask[]; answered: ChatAnswer[]};
/** `words`: the first line of the person's. `report`: what the coordinator said of the end. */
export type ChatTask = {id: string; words: string; repo: string; since: string; state: Given['state']; outcome: NonNullable<Given['outcome']>; report: string | null; agents: Started[]};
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

/** The number beside each tab. A tab without one has nothing to count. */
export function tabCounts({state: s, findings, inbox, under = {}, goals}: Board): Partial<Record<Tab, number>> {
  const count = <T>(of: Record<string, T>, keep: (item: T) => unknown) => Object.values(of).filter(keep).length;
  return {
    // No badge for none.
    ...(goals?.counts.goals ? {goals: goals.counts.goals} : {}),
    // With goals the hub counts it: every question, and what else waits on them (`goals.ts`).
    inbox: (goals && hasGoals(goals) ? goals.inbox : undefined) ?? (inbox ?? []).filter(item => !item.answer).length,
    kanban: kanbanCards(s as unknown as Fleet, Date.now()).filter(card => card.col !== 'done' && card.col !== 'owner').length,
    tree: new Set(Object.values(s.worktrees).map(w => `${w.state.host}:${w.state.repo}`)).size,
    agents: Object.keys(s.agents).filter(id => !under[id]).length,
    worktrees: Object.keys(s.worktrees).length,
    tasks: count(s.tasks, task => !TERMINAL.includes(taskState(task) ?? '')),
    resources: count(s.resources, resource => resource.holder),
    findings: findings.length,
    // Undelivered here, and what another fleet asked somebody here, each once.
    doorbells: new Set([
      ...Object.keys(s.mail).filter(id => s.mail[id].mail.state === 'sent'),
      ...Object.keys(s.peer_tells ?? {}).filter(id => waitsHere(s.peer_tells![id])),
    ]).size,
    hosts: Object.keys(s.hosts).length,
  };
}

export function age(ms: number): string {
  const s = Math.max(0, Math.round(ms / 1000));
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  if (s < 86400) return `${Math.floor(s / 3600)}h ${String(Math.floor((s % 3600) / 60)).padStart(2, '0')}m`;
  return `${Math.floor(s / 86400)}d`;
}
