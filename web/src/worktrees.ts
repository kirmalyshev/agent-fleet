// The Worktrees tab's rows. Ported from the old board's `worktreesTab`.
import {matches, shortId} from './findings.ts';
import {branchName, indexes, type Flag, type Fleet, type Procs, type Worktree} from './fleet.ts';

export type Row = {
  key: string;
  /** Absent for processes left by a worktree that was deleted. */
  worktree?: Worktree;
  branch: string;
  agents: string[];
  host: string;
  path: string;
  procs?: Procs | null;
  flags: Flag[];
};

/** `shown` is the table, `quiet` what folds: merged, clean, nobody in it, nothing running, nothing to see. */
export function worktreeRows(fleet: Fleet, filter: string): {shown: Row[]; quiet: Row[]} {
  const {state} = fleet;
  const ix = indexes(fleet);
  const procs = state.worktree_procs ?? {};
  const deleted = Object.keys(procs).filter(key => procs[key].procs?.orphaned && !state.worktrees[key]);
  const shown: Row[] = [];
  const quiet: Row[] = [];
  for (const key of [...Object.keys(state.worktrees), ...deleted]) {
    const worktree = state.worktrees[key]?.state;
    const running = procs[key]?.procs;
    const agents = ix.inWorktree.get(key) ?? [];
    if (!matches(filter, key, worktree?.branch, agents.join(' '))) continue;
    const row: Row = {
      key, worktree, branch: worktree ? branchName(worktree) : 'worktree deleted', agents: agents.map(shortId),
      host: worktree?.host ?? running?.host ?? '', path: worktree?.path ?? running?.path ?? '', procs: running, flags: ix.flags(key),
    };
    const isQuiet = worktree && worktree.in_main && !worktree.unpushed && !worktree.dirty
      && !agents.length && !ix.findingCount(key) && !(running && (running.procs || running.orphaned));
    (isQuiet ? quiet : shown).push(row);
  }
  return {shown, quiet};
}
