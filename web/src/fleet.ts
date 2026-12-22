// The parts of the hub's `/board` answer the tree and table tabs read, and what they share.
import {age, taskState, type Board, type Task} from './board.ts';

export type Finding = {kind: string; subject: string; detail: string};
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
export type Blocker = {task?: string | null; what: string; unblocks_when?: string | null};

export type Fleet = Board & {
  state: Board['state'] & {
    agents: Record<string, Agent>;
    tasks: Record<string, FleetTask>;
    worktrees: Record<string, {state: Worktree}>;
    worktree_procs?: Record<string, {procs?: Procs | null}>;
    blockers?: Record<string, Blocker>;
    episodes?: Record<string, {cause?: string; detail?: string}>;
  };
  findings: Finding[];
  worktree_of?: Record<string, string>;
};

export const TERMINAL = ['completed', 'failed', 'canceled'];
export const isOpenTask = (task: FleetTask) => !TERMINAL.includes(taskState(task) ?? '');
export const taskOwner = (task: FleetTask): string | null | undefined =>
  !task.phase ? task.owner : task.phase.kind === 'owned' ? (task.phase as {owner?: string}).owner : null;

export const short = (id: string | null | undefined) => (id ?? '').split('/').pop() ?? '';
export const home = (path: string | null | undefined) => (path ?? '').replace(/(^|[\s:+])\/(home|Users)\/[^/]+\//g, '$1~/');
export const mb = (kb: number) => (kb >= 1048576 ? `${(kb / 1048576).toFixed(1)} GB` : `${Math.round(kb / 1024)} MB`);
export const ago = (ts: string | null | undefined, now = Date.now()) => (ts ? age(now - Date.parse(ts)) : '');
export const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? '' : 's'}`;
export const branchName = (worktree: Worktree) => worktree.branch || 'detached HEAD';

/** True when `parts` hold what the filter asks for, or it asks for nothing. */
export const matches = (filter: string, ...parts: unknown[]) => {
  const wanted = filter.trim().toLowerCase();
  return !wanted || parts.join(' ').toLowerCase().includes(wanted);
};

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
