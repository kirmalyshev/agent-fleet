// The parts of the hub's `/board` answer the tree and table tabs read, and what they share.
import {age, taskState, type Board, type Finding, type Task} from './board.ts';

export type Usage = {cpu_pct?: number | null; rss_kb?: number | null};
export type Agent = {host: string; state: string; since?: string; usage?: Usage | null};
export type FleetTask = Task & {title?: string; url?: string | null; since?: string; owner?: string | null};
export type Worktree = {
  host: string;
  repo: string;
  path: string;
  branch?: string | null;
  unpushed?: number;
  dirty?: number;
  in_main?: boolean;
  last_commit?: string | null;
};
export type Procs = {host: string; path: string; procs: number; rss_kb: number; names: string[]; orphaned?: boolean};
export type Blocker = {task?: string | null; what: string; unblocks_when?: string | null; since?: string};

export type Fleet = Board & {
  state: Board['state'] & {
    agents: Record<string, Agent>;
    tasks: Record<string, FleetTask>;
    worktrees: Record<string, {state: Worktree}>;
    worktree_procs?: Record<string, {procs?: Procs | null}>;
    blockers?: Record<string, Blocker>;
    episodes?: Record<string, {cause?: string; detail?: string; since?: string}>;
  };
  worktree_of?: Record<string, string>;
  /** Each machine's heavy queue (#2598); a hub from before sends none. */
  heavy?: HeavyQueue[];
};

export const TERMINAL = ['completed', 'failed', 'canceled'];
export const isOpenTask = (task: FleetTask) => !TERMINAL.includes(taskState(task) ?? '');
export const taskOwner = (task: FleetTask): string | null | undefined =>
  !task.phase ? task.owner : task.phase.kind === 'owned' ? (task.phase as {owner?: string}).owner : null;

export const mb = (kb: number) => (kb >= 1048576 ? `${(kb / 1048576).toFixed(1)} GB` : `${Math.round(kb / 1024)} MB`);
export const ago = (ts: string | null | undefined, now = Date.now()) => (ts ? age(now - Date.parse(ts)) : '');
export const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? '' : 's'}`;
export const branchName = (worktree: Worktree) => worktree.branch || 'detached HEAD';

/** A task as a row names it: its id without `task:`, and what the hub knows about it. */
export type TaskRef = {name: string; title: string; state: string; url?: string | null};

export function taskRef(id: string, task: FleetTask): TaskRef {
  // A task made without a title carries its id as one.
  return {name: id.replace(/^task:/, ''), title: task.title && task.title !== id ? task.title : '', state: taskState(task) ?? '', url: task.url};
}

export type Flag = {kind: string; label: string; detail: string};

export type Indexes = {
  /** One entry per kind for each subject, counted, with every finding's detail. */
  flags: (subject: string) => Flag[];
  findingCount: (subject: string) => number;
  tasksOf: Map<string, [string, FleetTask][]>;
  inWorktree: Map<string, string[]>;
  blockers: Map<string, Blocker[]>;
};

const push = <T>(into: Map<string, T[]>, key: string, item: T) => {
  const list = into.get(key);
  if (list) list.push(item);
  else into.set(key, [item]);
};

export type HeavyJob = {pid: number; since: string; agent?: string | null; scope?: string | null};
export type HeavyQueue = {host: string; count: number; running: HeavyJob[]; waiting: HeavyJob[]; next?: string | null; oldest_only: boolean};

/** An agent that is done or idle while its job waits: where the job stands, as `ps` says it shorter. */
export function heavyWait({heavy = []}: {heavy?: HeavyQueue[]}, id: string, state?: string): string | undefined {
  if (state !== 'done' && state !== 'idle') return undefined;
  for (const q of heavy) {
    const at = q.waiting.findIndex(w => w.agent === id);
    if (at >= 0) return `waits for the machine, place ${at + 1} of ${q.waiting.length}`;
  }
  return undefined;
}

export function indexes({state, findings, worktree_of}: Fleet): Indexes {
  const bySubject = new Map<string, Finding[]>();
  for (const finding of findings) for (const subject of (finding.subject ?? '').split(' + ')) push(bySubject, subject, finding);
  const tasksOf = new Map<string, [string, FleetTask][]>();
  for (const [id, task] of Object.entries(state.tasks)) {
    const owner = taskOwner(task);
    if (owner && isOpenTask(task)) push(tasksOf, owner, [id, task]);
  }
  const blockers = new Map<string, Blocker[]>();
  for (const blocker of Object.values(state.blockers ?? {})) if (blocker.task) push(blockers, blocker.task, blocker);
  const inWorktree = new Map<string, string[]>();
  for (const [agent, worktree] of Object.entries(worktree_of ?? {})) push(inWorktree, worktree, agent);
  // Newest first: a row shows only the first of a long list.
  for (const list of tasksOf.values()) list.sort(([, a], [, b]) => Date.parse(b.since ?? '') - Date.parse(a.since ?? ''));
  return {
    flags: subject => {
      const byKind = new Map<string, string[]>();
      for (const finding of bySubject.get(subject) ?? []) push(byKind, finding.kind, finding.detail);
      return [...byKind].map(([kind, details]) => ({kind, label: details.length > 1 ? `${kind} ×${details.length}` : kind, detail: details.join('\n')}));
    },
    findingCount: subject => bySubject.get(subject)?.length ?? 0,
    tasksOf,
    inWorktree,
    blockers,
  };
}
