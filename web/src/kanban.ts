// Which column each card of the fleet goes in, ported from the board at `/` (`kanbanCards`).
import {taskState, TERMINAL, type Task} from './board.ts';
import type {TaskWait} from './waits.ts';

export type Agent = {state?: string; host?: string; since: string};
export type KTask = Task & {goal?: {goal: string} | null; title?: string; url?: string | null; since: string; blocked_by?: string[]; lead?: string | null; owner?: string | null; phase?: {owner?: string; last_owner?: string; released_at?: string}};
export type KAsk = {by: string; task?: string | null; question: string; options?: string[]; recommendation?: string | null; context?: string | null; cause?: string | null; since: string};
export type Spawn = {by: string; since: string; phase?: {phase?: string; tries?: number; attempt?: number}; request: {target: string; host: string; reason?: string}};
export type Fleet = {
  agents: Record<string, Agent>;
  tasks: Record<string, KTask>;
  asks?: Record<string, KAsk>;
  /** The card of each open ask passed on to the operator (#1750); the ask is in `asks` too. */
  passed?: Record<string, string>;
  queued?: Record<string, Spawn>;
  episodes?: Record<string, {cause: string; detail?: string; since: string; program?: {cause: string; detail?: string; since: string} | null}>;
  blockers?: Record<string, {task?: string | null; what: string; since: string}>;
  roles?: Record<string, {lead?: string | null}>;
};

export const COLUMNS = [['you', 'Waiting on you'], ['blocked', 'Blocked'], ['review', 'In review'], ['working', 'Working'], ['queued', 'Queued'], ['done', 'Done, 24 h']] as const;
export type Column = (typeof COLUMNS)[number][0] | 'owner' | 'idle';
export type KCard = {col: Column; since: string; who?: string | null; reason?: string; wait?: TaskWait; id?: string; task?: KTask; agent?: string; ask?: KAsk; askId?: string; spawn?: Spawn};

/** A column draws its first cards; Queued runs to hundreds. */
export const COLUMN_CAP = 50;
// "waiting" is an idle agent with nothing on screen: it asked nothing, so it is not for you (#1181).
const FOR_YOU = ['question', 'permission'];

export const taskOwner = (t: KTask) => (!t.phase ? t.owner : t.phase.kind === 'owned' ? t.phase.owner : null);
const previousOwner = (t: KTask) => (t.phase?.kind === 'orphaned' ? t.phase.last_owner : null);
export const ownerOrFinisher = (t: KTask) => (!t.phase ? t.owner : t.phase.kind === 'owned' ? t.phase.owner : t.phase.kind === 'finished' ? t.phase.last_owner : null);
const isOver = (t: KTask) => TERMINAL.includes(taskState(t) ?? '');
const short = (id: string) => id.replace(/^task:/, '');

/**
 * One card per open ask that no card passes on, per open task, per queued spawn, per agent with neither, and per task
 * finished in the last day. The first rule that matches picks the column. "owner" is not a
 * column: every open task with no live owner is in the "Needs an owner" group (#785).
 */
export function kanbanCards(s: Fleet, now: number, waits: Record<string, TaskWait> = {}): KCard[] {
  const cards: KCard[] = [];
  const tasked = new Set<string>();
  const askTask = new Set<string>();
  const askBy = new Set<string>();
  const blockers: Record<string, {what: string; since: string}[]> = {};
  for (const b of Object.values(s.blockers ?? {})) if (b.task) (blockers[b.task] ??= []).push(b);
  // Every open ask is its own card, whoever asked and however many a task has (#1181).
  for (const [id, ask] of Object.entries(s.asks ?? {})) {
    // One that another card passes on waits on that card, as in the Inbox (#1842). Its task and
    // asker get the card they would have without it.
    if (s.passed?.[id]) continue;
    if (ask.task) askTask.add(ask.task);
    askBy.add(ask.by);
    cards.push({col: 'you', ask, askId: id, who: ask.by, since: ask.since});
  }
  const why = (id: string | null, task: [string, KTask] | null): [Column, string, string] => {
    const agent = id ? s.agents[id] : undefined;
    const stuck = id ? s.episodes?.[id] : undefined;
    const t = task?.[1];
    if (stuck?.program?.cause === 'question') return ['you', stuck.program.detail || 'asks a question', stuck.program.since];
    if (t && taskState(t) === 'input-required') return ['you', 'input required', t.since];
    if (stuck && FOR_YOU.includes(stuck.cause)) return ['you', stuck.cause + (stuck.detail ? `: ${stuck.detail}` : ''), stuck.since];
    // Older snapshots default released_at to the epoch; that is "missing", not an age.
    if (t && !id) return ['owner', '', Date.parse(t.phase?.released_at ?? '') > 0 ? t.phase!.released_at! : t.since];
    const held = task ? (blockers[task[0]] ?? []) : [];
    if (held.length) return ['blocked', held[0].what, held[0].since];
    const waits = t ? (t.blocked_by ?? []).filter(d => s.tasks[d] && !isOver(s.tasks[d])) : [];
    if (t && waits.length) return ['blocked', `waits on ${waits.map(short).join(', ')}`, t.since];
    if (stuck && stuck.cause !== 'waiting') return ['blocked', stuck.cause + (stuck.detail ? `: ${stuck.detail}` : ''), stuck.since];
    if (agent?.state === 'blocked') return ['blocked', 'blocked', agent.since];
    if (t && /\/pull\/\d+/.test(t.url ?? '')) return ['review', '', t.since];
    if (agent?.state === 'working') return ['working', '', agent.since];
    // Queued is the spawn queue's column only: a task a live agent holds counts as its
    // work even before the pane shows it (#785).
    return [task ? 'working' : 'idle', '', t ? t.since : agent!.since];
  };
  for (const [id, task] of Object.entries(s.tasks)) {
    if (isOver(task)) {
      if (now - Date.parse(task.since) < 864e5) cards.push({col: 'done', id, task, who: ownerOrFinisher(task), since: task.since});
      continue;
    }
    const owner = taskOwner(task);
    const live = owner && s.agents[owner] ? owner : null;
    if (live) tasked.add(live);
    if (askTask.has(id)) continue;
    const [col, reason, since] = why(live, [id, task]);
    cards.push({col, id, task, who: owner || previousOwner(task), reason, since, wait: waits[id]});
  }
  for (const [id, spawn] of Object.entries(s.queued ?? {})) {
    if (spawn.phase?.phase === 'left') continue;
    cards.push({col: 'queued', id, spawn, who: spawn.by, reason: spawn.request.reason, since: spawn.since});
  }
  for (const id of Object.keys(s.agents)) {
    if (tasked.has(id) || askBy.has(id)) continue;
    const [col, reason, since] = why(id, null);
    cards.push({col, agent: id, who: id, reason, since});
  }
  return cards;
}

/** A column's cards, oldest first; what is done, newest first. */
export function column(cards: KCard[], col: Column): KCard[] {
  const sorted = cards.filter(c => c.col === col).sort((a, b) => Date.parse(a.since) - Date.parse(b.since));
  return col === 'done' ? sorted.reverse() : sorted;
}

export function matching(cards: KCard[], s: Fleet, filter: string, under: Record<string, string> = {}): KCard[] {
  const wanted = filter.trim().toLowerCase();
  if (!wanted) return cards;
  return cards.filter(c =>
    [c.id, c.task?.title, c.who, c.who ? under[c.who] : undefined, c.task?.lead, c.reason, c.wait?.who, c.ask?.question, c.spawn?.request.target, c.spawn?.request.host, c.who ? s.agents[c.who]?.host : undefined]
      .join(' ')
      .toLowerCase()
      .includes(wanted),
  );
}

/**
 * "Waiting on you" as drawn: a question the Inbox does not hold is its lead's to answer, so it
 * comes after what is the person's and is not in the count of what waits for them. Nor is one
 * whose answer is on its way (`onTheWay`), though its card stays for the Undo.
 */
export function yoursFirst(cards: KCard[], inbox: ReadonlySet<string>, onTheWay: ReadonlySet<string> = new Set()): {cards: KCard[]; yours: number} {
  const leads = cards.filter(c => c.askId !== undefined && !inbox.has(c.askId));
  const yours = cards.filter(c => !leads.includes(c));
  return {cards: [...yours, ...leads], yours: yours.filter(c => c.askId === undefined || !onTheWay.has(c.askId)).length};
}
