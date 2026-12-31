// The Worktrees tab's rows.
import {matches, shortId} from './findings.ts';
import {seatOf} from './team.ts';
import {branchName, indexes, taskRef, type TaskRef, type Flag, type Fleet, type Procs, type Worktree} from './fleet.ts';

export type Row = {
  key: string;
  /** Absent for processes left by a worktree that was deleted. */
  worktree?: Worktree;
  branch: string;
  /** Whom the row names (#1718), by id: a lead for its team's agents, who are in `members`. */
  agents: string[];
  members: string[];
  /** The open tasks of the agents in it. */
  tasks: TaskRef[];
  host: string;
  path: string;
  procs?: Procs | null;
  flags: Flag[];
};

/** `shown` is the table, `quiet` what folds: merged, clean, nobody in it, nothing running, nothing to see. */
export type Group = {repo: string; shown: Row[]; quiet: Row[]};

/** One group per repository, by name; the worktrees that are gone, whose repository nobody knows, come last. */
/** `keep`: a key that shows whatever the filter says, as the address names it. */
export function worktreeRows(fleet: Fleet, filter: string, keep?: string | null): Group[] {
  const {state} = fleet;
  const ix = indexes(fleet);
  const procs = state.worktree_procs ?? {};
  const deleted = Object.keys(procs).filter(key => procs[key].procs?.orphaned && !state.worktrees[key]);
  const groups = new Map<string, Group>();
  for (const key of [...Object.keys(state.worktrees), ...deleted]) {
    const worktree = state.worktrees[key]?.state;
    const running = procs[key]?.procs;
    const agents = ix.inWorktree.get(key) ?? [];
    // Newest first across the agents, not agent by agent: a row shows only the first of them.
    const tasks = agents
      .flatMap(id => ix.tasksOf.get(id) ?? [])
      .sort(([, a], [, b]) => Date.parse(b.since ?? '') - Date.parse(a.since ?? ''))
      .map(([id, task]) => taskRef(id, task));
    const repo = worktree?.repo.split('/').pop() ?? '';
    const heads = agents.map(id => seatOf(fleet, id));
    if (key !== keep && !matches(filter, key, repo, worktree?.branch, agents.join(' '), heads.map(shortId).join(' '), tasks.map(t => `${t.name} ${t.title}`).join(' '))) continue;
    const row: Row = {
      key, worktree, branch: worktree ? branchName(worktree) : 'worktree deleted', agents: [...new Set(heads)], members: agents.filter((id, i) => heads[i] !== id), tasks,
      host: worktree?.host ?? running?.host ?? '', path: worktree?.path ?? running?.path ?? '', procs: running, flags: ix.flags(key),
    };
    const isQuiet = worktree && worktree.in_main && !worktree.unpushed && !worktree.dirty
      && !agents.length && !ix.findingCount(key) && !(running && (running.procs || running.orphaned));
    const group = groups.get(repo) ?? {repo, shown: [], quiet: []};
    (isQuiet ? group.quiet : group.shown).push(row);
    groups.set(repo, group);
  }
  return [...groups.values()].sort((a, b) => Number(!a.repo) - Number(!b.repo) || a.repo.localeCompare(b.repo));
}
