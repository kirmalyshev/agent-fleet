// The Tree tab's rows: repository, worktree, agent, task. Ported from the old board's `treeTab`.
import {matches, shortId} from './findings.ts';
import {taskState} from './board.ts';
import {branchName, indexes, isOpenTask, taskOwner, type Blocker, type Flag, type Fleet, type FleetTask, type Indexes, type Procs, type Usage, type Worktree} from './fleet.ts';

export type TaskRow = {id: string; name: string; state: string; title: string; url?: string | null; since?: string; blockers: Blocker[]};
export type AgentRow = {
  id: string; name: string; state: string; host: string; since?: string; usage?: Usage | null;
  stuck?: {cause?: string; detail?: string}; flags: Flag[]; tasks: TaskRow[];
};
export type WorktreeRow = {
  key: string; worktree: Worktree; branch: string; isMain: boolean; weight: number; isOpen: boolean;
  procs?: Procs | null; flags: Flag[]; agents: AgentRow[];
};
export type RepoRow = {
  key: string; name: string; host: string; worktrees: number; agents: number;
  working: number; unsaved: number; findings: number; active: WorktreeRow[]; quiet: WorktreeRow[];
};
export type Tree = {repos: RepoRow[]; loose: AgentRow[]; unowned: TaskRow[]};

const QUIET = 4;

function taskRow(ix: Indexes, [id, task]: [string, FleetTask]): TaskRow {
  return {id, name: id.replace(/^task:/, ''), state: taskState(task) ?? '', title: task.title ?? '', url: task.url, since: task.since, blockers: ix.blockers.get(id) ?? []};
}

export function treeRows(fleet: Fleet, filter: string): Tree {
  const {state} = fleet;
  const ix = indexes(fleet);
  const agentRow = (id: string): AgentRow => {
    const agent = state.agents[id];
    return {
      id, name: shortId(id), state: agent?.state ?? 'unknown', host: agent?.host ?? '', since: agent?.since, usage: agent?.usage,
      stuck: state.episodes?.[id], flags: ix.flags(id), tasks: (ix.tasksOf.get(id) ?? []).map(entry => taskRow(ix, entry)),
    };
  };

  const repos = new Map<string, {host: string; repo: string; worktrees: [string, Worktree][]}>();
  for (const [key, {state: worktree}] of Object.entries(state.worktrees)) {
    const repoKey = `${worktree.host}:${worktree.repo}`;
    const repo = repos.get(repoKey) ?? {host: worktree.host, repo: worktree.repo, worktrees: []};
    repo.worktrees.push([key, worktree]);
    repos.set(repoKey, repo);
  }
  /** 0 someone works there, 1 an agent is there, 2 a finding, 3 unsaved work, 4 quiet. */
  const weight = (key: string, worktree: Worktree) => {
    const agents = ix.inWorktree.get(key) ?? [];
    if (agents.some(id => state.agents[id]?.state === 'working')) return 0;
    if (agents.length) return 1;
    if (ix.findingCount(key)) return 2;
    return worktree.unpushed || worktree.dirty ? 3 : QUIET;
  };
  const worktreeRow = ([key, worktree]: [string, Worktree]): WorktreeRow => {
    const agents = ix.inWorktree.get(key) ?? [];
    return {
      key, worktree, branch: branchName(worktree), isMain: worktree.path === worktree.repo, weight: weight(key, worktree),
      isOpen: agents.length > 0 || ix.findingCount(key) > 0, procs: state.worktree_procs?.[key]?.procs, flags: ix.flags(key),
      agents: agents.map(agentRow),
    };
  };

  const last = (path: string) => (path ?? '').split('/').pop() ?? '';
  const shown = [...repos]
    .filter(([, repo]) => matches(filter, repo.repo, repo.host, ...repo.worktrees.map(([key, w]) => `${w.branch ?? ''} ${(ix.inWorktree.get(key) ?? []).join(' ')}`)))
    .sort(([, a], [, b]) => last(a.repo).localeCompare(last(b.repo)) || a.host.localeCompare(b.host))
    .map(([key, repo]): RepoRow => {
      const rows = repo.worktrees.map(worktreeRow).sort((a, b) => a.weight - b.weight || (a.worktree.branch ?? '').localeCompare(b.worktree.branch ?? ''));
      const agents = rows.flatMap(row => row.agents);
      return {
        key, name: last(repo.repo), host: repo.host, worktrees: rows.length, agents: agents.length,
        working: agents.filter(agent => agent.state === 'working').length,
        unsaved: rows.filter(row => row.worktree.unpushed || row.worktree.dirty).length,
        findings: rows.reduce((n, row) => n + ix.findingCount(row.key), 0) + agents.reduce((n, agent) => n + ix.findingCount(agent.id), 0),
        active: rows.filter(row => row.weight < QUIET),
        quiet: rows.filter(row => row.weight === QUIET),
      };
    });

  const placed = new Set(Object.keys(fleet.worktree_of ?? {}));
  const loose = Object.keys(state.agents)
    .filter(id => !placed.has(id) && matches(filter, id, state.agents[id].host, state.agents[id].state))
    .sort()
    .map(agentRow);
  const unowned = Object.entries(state.tasks)
    .filter(([id, task]) => isOpenTask(task) && !state.agents[taskOwner(task) ?? ''] && matches(filter, id, task.title))
    .map(entry => taskRow(ix, entry));
  return {repos: shown, loose, unowned};
}
