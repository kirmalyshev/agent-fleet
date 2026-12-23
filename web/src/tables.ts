// What the Tasks and Agents tabs list, ported from the board at `/` (`tasksTab`, `gatesPanel`,
// `agentsTab`, `findingBadges`).
import {taskState, TERMINAL, type Board, type Finding} from './board.ts';
import {findingPlain, matches} from './findings.ts';
import {taskRef, type TaskRef} from './fleet.ts';
import {ownerOrFinisher, taskOwner, type Agent, type KTask} from './kanban.ts';

const WEEK_MS = 7 * 864e5;
const GATES = 10;
/** What needs a look comes first. */
const AGENT_ORDER = ['blocked', 'unknown', 'working', 'idle', 'done'];

export type Usage = {cpu_pct?: number | null; rss_kb?: number | null};
export type Gate = {gate: string; project: string; sha?: string | null; state: string; verdict?: string | null; since: string; lanes: Record<string, {result: string; secs: number}>};
export type FindingTag = {kind: string; label: string; details: string[]; needsYou: boolean};

const isOver = (task: KTask) => TERMINAL.includes(taskState(task) ?? '');

/** One tag per kind of finding about `subject`, counted, with every detail. */
export function findingTags(findings: Finding[], subject: string): FindingTag[] {
  const kinds = new Map<string, string[]>();
  for (const f of findings) {
    if (!f.subject.split(' + ').includes(subject)) continue;
    kinds.set(f.kind, [...(kinds.get(f.kind) ?? []), f.detail]);
  }
  return [...kinds].map(([kind, details]) => ({kind, details, label: details.length > 1 ? `${kind} ×${details.length}` : kind, needsYou: findingPlain(kind).you}));
}

export type AgentRow = {
  id: string;
  state: string;
  stuck?: {cause: string; detail?: string};
  since: string;
  usage?: Usage | null;
  tasks: TaskRef[];
  role: string;
  lead: string;
  branch: string;
  host: string;
  findings: FindingTag[];
};

/** Why the agent stopped, as the host classified it. */
const stuckOf = (stop?: {cause?: string; detail?: string}) => (stop?.cause ? {cause: stop.cause, detail: stop.detail} : undefined);

export function agentRows({state: s, findings, worktree_of = {}}: Board, filter: string): AgentRow[] {
  const agents = s.agents as Record<string, Agent & {usage?: Usage | null}>;
  const owned: Record<string, TaskRef[]> = {};
  for (const [id, task] of Object.entries(s.tasks as Record<string, KTask>).sort(([, a], [, b]) => Date.parse(b.since) - Date.parse(a.since))) {
    const owner = taskOwner(task);
    if (owner && !isOver(task)) (owned[owner] ??= []).push(taskRef(id, task));
  }
  // Started by hand: the fleet does not retire these (#1382).
  const adopted = new Set(Object.values(s.spawns ?? {}).filter(sp => sp.adopted).map(sp => sp.request.agent));
  const rank = (state?: string) => AGENT_ORDER.indexOf(state ?? 'unknown');
  return Object.entries(agents)
    .filter(([id, a]) => matches(filter, id, a.host ?? '', a.state ?? '', (owned[id] ?? []).map(t => `${t.name} ${t.title}`).join(' '), worktree_of[id] ?? '', s.roles?.[id]?.level ?? '', s.roles?.[id]?.domain ?? ''))
    .sort(([ia, a], [ib, b]) => rank(a.state) - rank(b.state) || (a.host ?? '').localeCompare(b.host ?? '') || ia.localeCompare(ib))
    .map(([id, a]) => {
      const role = s.roles?.[id];
      const worktree = s.worktrees[worktree_of[id]];
      return {
        id,
        state: a.state ?? 'unknown',
        stuck: stuckOf(s.episodes?.[id]),
        since: a.since,
        usage: a.usage,
        tasks: owned[id] ?? [],
        role: [role?.level, role?.domain, adopted.has(id) ? 'adopted' : ''].filter(Boolean).join(' · '),
        lead: role?.lead ?? '',
        branch: worktree ? (worktree.state.branch ?? 'detached HEAD') : '',
        host: a.host ?? '',
        findings: findingTags(findings, id),
      };
    });
}

export type OutsideRow = {id: string; program: string; folder: string; host: string; since: string};

/** The sessions outside the fleet: by host, the longest running first. They are not fleet agents. */
export function outsideRows({state: s}: Board, filter: string): OutsideRow[] {
  return Object.entries(s.unmanaged ?? {})
    .map(([id, u]) => ({id, program: u.program, folder: u.cwd ?? '?', host: u.host, since: u.started ?? u.since}))
    .filter(u => matches(filter, u.program, u.folder, u.host))
    .sort((a, b) => a.host.localeCompare(b.host) || Date.parse(a.since) - Date.parse(b.since) || a.id.localeCompare(b.id));
}

export type TaskRow = {id: string; state: string; owner: string; blockers: string[]; since: string; title: string; url?: string | null};

/**
 * Open tasks first, then ended ones, newest first. Without `showAll`: the open ones and those
 * ended in the last 7 days. `matched` counts what the filter leaves before that cut.
 */
export function taskRows({state: s}: Board, filter: string, showAll: boolean, now: number): {rows: TaskRow[]; matched: number} {
  const blockers: Record<string, string[]> = {};
  for (const b of Object.values(s.blockers ?? {})) if (b.task) (blockers[b.task] ??= []).push(b.what);
  const all = Object.entries(s.tasks as Record<string, KTask>)
    .filter(([id, t]) => matches(filter, id, t.title ?? '', ownerOrFinisher(t) ?? '', taskState(t) ?? ''))
    .sort(([ia, a], [ib, b]) => Number(isOver(a)) - Number(isOver(b)) || Date.parse(b.since) - Date.parse(a.since) || ia.localeCompare(ib));
  const shown = showAll ? all : all.filter(([, t]) => !isOver(t) || now - Date.parse(t.since) < WEEK_MS);
  const rows = shown.map(([id, t]) => ({id, state: taskState(t) ?? '', owner: ownerOrFinisher(t) ?? '', blockers: blockers[id] ?? [], since: t.since, title: t.title ?? '', url: t.url}));
  return {rows, matched: all.length};
}

export type GateRow = Gate & {id: string; isLatest: boolean};

/** The newest release gate runs. Only the newest run of a gate says what is broken now. */
export function gateRows({state: s}: Board, filter: string): GateRow[] {
  const seen = new Set<string>();
  return Object.entries((s.gates ?? {}) as Record<string, Gate>)
    .reverse()
    .map(([id, g]) => {
      const key = `${g.project} ${g.gate}`;
      const isLatest = !seen.has(key);
      seen.add(key);
      return {...g, id, isLatest};
    })
    .slice(0, GATES)
    .filter(g => matches(filter, g.id, g.gate, g.project, g.sha ?? '', g.state));
}

export function megabytes(kb: number): string {
  return kb >= 1048576 ? `${(kb / 1048576).toFixed(1)} GB` : `${Math.round(kb / 1024)} MB`;
}
