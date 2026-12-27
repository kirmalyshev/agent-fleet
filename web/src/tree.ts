// The Tree tab's rows: repository, worktree, agent, task.
import {matches, shortId} from './findings.ts';
import {taskState} from './board.ts';
import {agentRows} from './tables.ts';
import {foldsUnder, summary, type Team} from './team.ts';
import {branchName, indexes, isOpenTask, taskOwner, type Blocker, type Flag, type Fleet, type FleetTask, type Indexes, type Procs, type Usage, type Worktree, heavyWait} from './fleet.ts';

export type TaskRow = {id: string; name: string; state: string; title: string; url?: string | null; since?: string; blockers: Blocker[]};
export type AgentRow = {
  id: string; name: string; state: string; waits?: string; host: string; since?: string; usage?: Usage | null;
  stuck?: {cause?: string; detail?: string}; flags: Flag[]; tasks: TaskRow[];
};
export type WorktreeRow = {
  key: string; worktree: Worktree; branch: string; isMain: boolean; weight: number; isOpen: boolean;
  procs?: Procs | null; flags: Flag[]; agents: AgentRow[];
};
/** A lead's team among some rows: folded, unless a filter found one of them. */
export type TeamNode<T> = Team & {head: string; name: string; rows: T[]; findings: number; isFound: boolean};
export type RepoRow = {
  teams: TeamNode<WorktreeRow>[];
  key: string; name: string; host: string; worktrees: number; agents: number;
  working: number; unsaved: number; findings: number; active: WorktreeRow[]; quiet: WorktreeRow[];
};
export type Tree = {repos: RepoRow[]; loose: AgentRow[]; looseTeams: TeamNode<AgentRow>[]; unowned: TaskRow[]};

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
      id, name: shortId(id), state: agent?.state ?? 'unknown', waits: heavyWait(fleet, id, agent?.state), host: agent?.host ?? '', since: agent?.since, usage: agent?.usage,
      stuck: state.episodes?.[id], flags: ix.flags(id), tasks: (ix.tasksOf.get(id) ?? []).map(entry => taskRow(ix, entry)),
    };
  };

  const under = fleet.under ?? {};
  const rows = new Map(agentRows(fleet, '').map(row => [row.id, row]));
  const asks = state.asks as Record<string, {by: string}> | undefined;
  /** The rows whose agents all stand under one seat, by seat, apart from those that stay. */
  const byTeam = <T>(all: T[], agentsOf: (row: T) => string[], words: (row: T) => string, keyOf?: (row: T) => string) => {
    const own: T[] = [];
    const teams = new Map<string, T[]>();
    for (const row of all) {
      const head = foldsUnder(under, agentsOf(row));
      if (!head) own.push(row);
      else teams.set(head, [...(teams.get(head) ?? []), row]);
    }
    const nodes = [...teams].map(([head, members]): TeamNode<T> => {
      const ids = members.flatMap(agentsOf);
      return {
        ...summary(ids.flatMap(id => rows.get(id) ?? []), asks),
        head, name: shortId(head), rows: members,
        // Counted as the repository's row counts them: the worktrees' and their agents'.
        findings: [...(keyOf ? members.map(keyOf) : []), ...ids].reduce((n, subject) => n + ix.findingCount(subject), 0),
        isFound: !!filter.trim() && members.some(row => matches(filter, words(row), ...agentsOf(row))),
      };
    });
    return {own, teams: nodes.sort((a, b) => Number(!a.wrong) - Number(!b.wrong) || a.name.localeCompare(b.name))};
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
      const {own, teams} = byTeam(rows.filter(row => row.weight < QUIET), row => row.agents.map(a => a.id), row => row.branch, row => row.key);
      return {
        teams,
        key, name: last(repo.repo), host: repo.host, worktrees: rows.length, agents: agents.length,
        working: agents.filter(agent => agent.state === 'working').length,
        unsaved: rows.filter(row => row.worktree.unpushed || row.worktree.dirty).length,
        findings: rows.reduce((n, row) => n + ix.findingCount(row.key), 0) + agents.reduce((n, agent) => n + ix.findingCount(agent.id), 0),
        active: own,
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
  const free = byTeam(loose, agent => [agent.id], agent => agent.name);
  return {repos: shown, loose: free.own, looseTeams: free.teams, unowned};
}
