// The overview of the Stats page (#2725): six boxes and a row of small numbers, out of `GET /did`,
// `GET /did/field` and `GET /disk`. What has not happened, or the hub does not say, has no box:
// never a zero. The minutes and their sum are the hub's (`src/saved.rs`).
import type {Field} from './field.ts';
import {size, type Told} from './freed.ts';
import {count} from './tokens.ts';

type Apart = {all: number; apart: number};
/** `what`: `task`, `question`, `sent_back`, `hung`, or one a newer hub counts. */
export type Saved = {lines: {what: string; n: number; each: number}[]; minutes: number; since?: string};
export type Period = {
  /** Absent: the whole log. */
  days?: number;
  tasks: number; without_card: number;
  settled: Apart; sent_back: Apart; hung: Apart;
  handed: number; closed: number; folders: number; goals_reached: number;
  /** Absent while the hub reads its decisions. */
  decisions?: {product: number; unnamed: number};
  /** Absent under one minute. */
  saved?: Saved;
  /** Absent from a hub from before, which counts seven days alone in `/did/field`. */
  tokens?: number; merged?: number; asked?: number;
};
/** The first day the log holds each kind. */
type Since = Partial<Record<'tasks' | 'cards' | 'settled' | 'sent_back' | 'hung' | 'handed' | 'closed' | 'folders' | 'decisions' | 'tokens' | 'log', string | null>>;
/** What the page's switch chooses. */
export type Span = '7' | '30' | 'all';
export const daysIn = (span: Span) => (span === 'all' ? undefined : Number(span));
/** `GET /did`, as far as the overview reads it; no `kinds` from a hub from before. */
export type Did = {since?: {merges?: string | null}; kinds?: {goals_open: number; since?: Since; periods: Period[]}};

/** `how`: what the sign in the corner opens. */
export type How = {title: string; facts: [string, string][]};
export type Box = {name: string; about?: string; big: string; unit: string; small: string; how?: How; /** The list it leads to (`names.ts`). */ to: string};

const n = (value: number) => value.toLocaleString('en');
const of = (value: number, one: string, many: string) => `${n(value)} ${value === 1 ? one : many}`;
export const longDay = (day: string) => new Date(`${day}T00:00:00Z`).toLocaleDateString('en-GB', {day: 'numeric', month: 'long', timeZone: 'UTC'});

/** The days counted, both ends in: "24 to 30 December", "28 December to 3 January". */
export const daysSaid = (from: string, to: string) =>
  from === to ? longDay(to) : `${from.slice(0, 7) === to.slice(0, 7) ? Number(from.slice(8)) : longDay(from)} to ${longDay(to)}`;

/** The days a header of 7 or 30 days names: none before the log's first. */
export function spanSaid(did: Did | null, field: Field): string {
  const log = did?.kinds?.since?.log;
  return daysSaid(log && log > field.from ? log : field.from, field.to);
}

/** `other`: beside counted tasks, whose own questions, changes and commands are not counted again. */
function line({what, n: value}: Saved['lines'][number], other: boolean): string {
  const others = other ? 'other ' : '';
  switch (what) {
    case 'task': return of(value, 'task without a question to you', 'tasks without a question to you');
    case 'question': return `${of(value, `${others}question`, `${others}questions`)} settled`;
    case 'sent_back': return `${of(value, `${others}change`, `${others}changes`)} sent back`;
    case 'hung': return `${of(value, `${others}hung command`, `${others}hung commands`)} ended`;
    // Said without its name, so that the rows still add up to the hub's sum.
    default: return of(value, 'other thing', 'other things');
  }
}

function time(saved: Saved): Box {
  const hours = Math.floor(saved.minutes / 60);
  const [big, unit] = hours ? [hours, hours === 1 ? 'hour' : 'hours'] : [saved.minutes, saved.minutes === 1 ? 'minute' : 'minutes'];
  const other = saved.lines.some(l => l.what === 'task');
  return {
    name: 'Time saved', about: 'about', big: n(big),
    // Beside the number: without it the number would be wrong for the period.
    unit: saved.since ? `${unit} since ${longDay(saved.since)}` : unit,
    small: 'of your time, our estimate', to: 'tasks',
    how: {
      title: 'Our estimate, not measured',
      facts: [...saved.lines.map((l): [string, string] => [line(l, other), `${l.each} min${l.n > 1 ? ' each' : ''}`]), ['In all', `${n(saved.minutes)} min`]],
    },
  };
}

/** `isKnown`: through the whole period a task without a card can be told from one with. */
function work(p: Period, changes: number, isKnown: boolean, late: string): Box {
  const alone = !isKnown ? '' : p.without_card === p.tasks ? 'without a question to you' : p.without_card ? `${n(p.without_card)} without a question to you` : '';
  return {
    name: 'Work done', to: 'tasks', big: n(p.tasks), unit: p.tasks === 1 ? 'task finished' : 'tasks finished',
    small: [alone, changes ? `${of(changes, 'change', 'changes')} merged${late}` : ''].filter(Boolean).join(', '),
  };
}

function decisions({product, unnamed}: NonNullable<Period['decisions']>, late: string): Box {
  return {
    name: 'Your decisions', to: 'decisions', big: n(product), unit: `about the product${late}`, small: 'what to build and how it looks',
    how: unnamed ? {title: `At least ${n(product)}`, facts: [[`We cannot tell what ${of(unnamed, 'more answer of yours is', 'more answers of yours are')} about.`, '']]} : undefined,
  };
}

/** All rows of a list, those the hub left out too. */
const all = (field: Field, list: 'changes' | 'questions') => field[list].length + (field.left_out?.[list] ?? 0);

/** `to`: a list, or `tokens`, that view of the squares; absent where nothing below says more. */
export type Small = {text: string; to?: string};
export type Overview = {boxes: Box[]; row: Small[]};

/** The first day a span counts from; of the whole log, the first day anything is held. */
export function fromOf(did: Did, field: Field, span: Span): string {
  if (span !== 'all') return field.from;
  return Object.entries(did.kinds?.since ?? {}).flatMap(([kind, day]) => (day && kind !== 'log' ? [day] : [])).sort()[0] ?? field.from;
}

/** The day from which a task that asked the person can be told from one that did not, where the period holds days
 * before it: then nothing is said of the two. A log that began later lacks nothing. */
export function cardsFrom(did: Did, field: Field, span: Span): string | undefined {
  const {cards, log} = did.kinds?.since ?? {};
  return cards && log && cards > log && cards > fromOf(did, field, span) ? cards : undefined;
}

/** Whether the squares have two days to show: before that there is nothing to compare. */
export const hasDays = (field: Field) => Object.values(field.since).some(day => !!day && day < field.to);

export const periodOf = (did: Did | null, span: Span) => did?.kinds?.periods.find(period => period.days === daysIn(span));

/** The boxes and the row of the span; null from a hub that does not count them. `field` ends today. */
export function overviewOf(did: Did, field: Field, disk: Told | null, span: Span = '7'): Overview | null {
  const p = periodOf(did, span);
  if (!did.kinds || !p) return null;
  const from = fromOf(did, field, span);
  // Said where the log holds a kind for fewer days than the page is about: the number would be wrong without.
  const after = (first?: string | null) => (span !== '7' && first && first > from ? ` since ${longDay(first)}` : '');
  const late = (kind: keyof Since) => after(did.kinds!.since?.[kind]);
  const open = did.kinds.goals_open;
  const asked = p.asked ?? all(field, 'questions');
  const bytes = (disk?.measured?.cuts ?? []).filter(c => c.day >= from && c.day <= field.to).reduce((sum, c) => sum + c.bytes, 0);
  const [freed, unit] = size(bytes).split(' ');
  // As beside the time saved: the disk was measured for fewer days than the box is about.
  const measured = disk?.measured?.since?.slice(0, 10);
  const freedLate = measured && measured > from ? ` since ${longDay(measured)}` : '';
  const boxes: (Box | false | undefined)[] = [
    p.saved && time(p.saved),
    p.settled.all > 0 && {name: 'Attention saved', to: 'settled', big: n(p.settled.all), unit: `${p.settled.all === 1 ? 'question' : 'questions'} settled without you${late('settled')}`, small: asked && !late('settled') ? `${n(asked)} came to you` : ''},
    bytes > 0 && {name: 'Space freed', to: 'folders', big: freed, unit: `${unit}${freedLate}`, small: p.folders ? `${of(p.folders, 'agent’s folder', 'agents’ folders')}${late('folders') && `${late('folders')},`} and other leftovers` : ''},
    p.tasks > 0 && work(p, p.merged ?? all(field, 'changes'), !cardsFrom(did, field, span), after(did.since?.merges)),
    p.decisions && p.decisions.product > 0 && decisions(p.decisions, late('decisions')),
    p.goals_reached > 0 ? {name: 'Goals', to: 'goals', big: n(p.goals_reached), unit: 'reached', small: open ? `${n(open)} open` : ''}
      : open > 0 && {name: 'Goals', to: 'goals', big: n(open), unit: 'open', small: span === 'all' ? 'none reached yet' : 'none reached in these days'},
  ];
  const tokens = p.tokens ?? field.tokens.total.output;
  const row: (Small | false)[] = [
    tokens > 0 && {text: `${count(tokens)} tokens written${late('tokens')}`, to: 'tokens'},
    p.closed > 0 && {text: `${of(p.closed, 'agent', 'agents')} closed${late('closed')}`},
    p.hung.all > 0 && {text: `${of(p.hung.all, 'hung command', 'hung commands')} ended${late('hung')}`},
    p.sent_back.all > 0 && {text: `${of(p.sent_back.all, 'change', 'changes')} sent back${late('sent_back')}`, to: 'back'},
    p.handed > 0 && {text: `${of(p.handed, 'handover', 'handovers')} to a new agent${late('handed')}`},
  ];
  return {boxes: boxes.filter(box => !!box), row: row.filter(small => !!small)};
}
