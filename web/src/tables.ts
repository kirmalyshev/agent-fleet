// What the Tasks and Agents tabs list, ported from the board at `/` (`tasksTab`, `gatesPanel`,
// `agentsTab`, `findingBadges`).
import type {TaskWait} from './waits.ts';
import {seatOf} from './team.ts';
import {restWord} from './atRest.ts';
import {taskState, TERMINAL, type Board, type Finding} from './board.ts';
import {findingPlain, matches, shortId} from './findings.ts';
import {taskRef, type TaskRef, heavyWait} from './fleet.ts';
import {ownerOrFinisher, taskOwner, type Agent, type KTask} from './kanban.ts';
import {NO_OWNER, NO_VIEW, type Facet, type SortKey, type TaskView} from './taskView.ts';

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
  /** Said in place of the state: its job waits in the heavy queue, or why it rests. */
  waits?: string;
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

export function agentRows({state: s, findings, worktree_of = {}, heavy, rest}: Board, filter: string): AgentRow[] {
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
        waits: heavyWait({heavy}, id, a.state) ?? restWord(rest, id),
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

/** `head` is whom the row names for `owner` (#1718): the lead of its team. */
export type TaskRow = {id: string; state: string; owner: string; head: string; blockers: string[]; since: string; title: string; url?: string | null; wait?: TaskWait};

/** A task's states in the order the work goes through them, not by letter. */
const TASK_ORDER = ['submitted', 'working', 'waits', 'input-required', ...TERMINAL];
const workRank = (state: string) => (TASK_ORDER.indexOf(state) + 1 || TASK_ORDER.length + 1) - 1;

/** `task:<project>/<name>`; a task named without a project has none. */
const projectOf = (id: string) => /^task:([^/]+)\//.exec(id)?.[1] ?? '';

const byName = (a: string, b: string) => a.localeCompare(b, undefined, {numeric: true});

const FACET_OF: Record<Facet, (row: TaskRow) => string> = {state: r => r.state, owner: r => r.head || NO_OWNER, project: r => projectOf(r.id)};

/** Ascending, as a column's header sorts. `For` ascending is the shortest first. */
const COMPARE: Record<SortKey, (a: TaskRow, b: TaskRow) => number> = {
  id: (a, b) => byName(a.id, b.id),
  title: (a, b) => byName(a.title, b.title),
  state: (a, b) => workRank(a.state) - workRank(b.state),
  // By the name the cell shows; no owner last.
  owner: (a, b) => Number(!a.head) - Number(!b.head) || byName(shortId(a.head), shortId(b.head)) || byName(a.head, b.head),
  blockers: (a, b) => a.blockers.length - b.blockers.length,
  since: (a, b) => Date.parse(b.since) - Date.parse(a.since),
};

function everyTask(board: Board): TaskRow[] {
  const {state: s} = board;
  const blockers: Record<string, string[]> = {};
  for (const b of Object.values(s.blockers ?? {})) if (b.task) (blockers[b.task] ??= []).push(b.what);
  return Object.entries(s.tasks as Record<string, KTask>).map(([id, t]) => {
    const owner = ownerOrFinisher(t) ?? '';
    // A task in work that waits is shown, filtered and sorted as `waits`; what is stored stays `working`.
    const wait = board.waits?.[id];
    const stored = taskState(t) ?? '';
    return {id, state: wait?.holds && stored === 'working' ? 'waits' : stored, owner, head: owner && seatOf(board as Parameters<typeof seatOf>[0], owner, t.lead), blockers: blockers[id] ?? [], since: t.since, title: t.title ?? '', url: t.url, wait};
  });
}

/** What each of the Tasks tab's filters can be set to: what the tasks have, and what is already set. */
export function taskChoices(board: Board, view: TaskView): Record<Facet, string[]> {
  const rows = everyTask(board);
  const values = (facet: Facet) => [...new Set([...rows.map(FACET_OF[facet]), ...view[facet]])].filter(Boolean);
  return {
    state: values('state').sort((a, b) => workRank(a) - workRank(b) || byName(a, b)),
    owner: values('owner').sort((a, b) => Number(a === NO_OWNER) - Number(b === NO_OWNER) || byName(shortId(a), shortId(b)) || byName(a, b)),
    project: values('project').sort(byName),
  };
}

/**
 * Open tasks first, then ended ones, newest first; a view's order goes before that. Without
 * `showAll`: the open ones and those ended in the last 7 days. `matched` counts what the filters
 * leave before that cut, `unfiltered` what the cut leaves with no filter.
 */
export function taskRows(board: Board, filter: string, showAll: boolean, now: number, view: TaskView = NO_VIEW, hasEnded = true): {rows: TaskRow[]; matched: number; unfiltered: number} {
  // What failed is never folded away: a week's failures stand with the open ones.
  const isShown = (r: TaskRow) => r.id === view.task || !TERMINAL.includes(r.state)
    || ((hasEnded || r.state === 'failed') && (showAll || now - Date.parse(r.since) < WEEK_MS));
  const every = everyTask(board);
  const all = every
    .filter(r => !view.task || r.id === view.task)
    .filter(r => matches(filter, r.id, r.title, r.owner, r.head, r.state))
    // A link kept from before #1718 names the agent itself in `owner`: it still finds that agent's tasks.
    .filter(r => (Object.keys(FACET_OF) as Facet[]).every(f => !view[f].length || view[f].includes(FACET_OF[f](r)) || (f === 'owner' && view[f].includes(r.owner))))
    .sort((a, b) => Number(TERMINAL.includes(a.state)) - Number(TERMINAL.includes(b.state)) || Date.parse(b.since) - Date.parse(a.since) || a.id.localeCompare(b.id));
  const rows = all.filter(isShown);
  // Sorting keeps the order above among equals.
  const {sort} = view;
  if (sort) rows.sort((a, b) => (sort.isDescending ? -1 : 1) * COMPARE[sort.key](a, b));
  return {rows, matched: all.length, unfiltered: every.filter(isShown).length};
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
