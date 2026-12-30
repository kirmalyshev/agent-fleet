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
};
/** `GET /did`, as far as the overview reads it; no `kinds` from a hub from before. */
export type Did = {kinds?: {goals_open: number; periods: Period[]}};

/** `how`: what the sign in the corner opens. */
export type How = {title: string; facts: [string, string][]};
export type Box = {name: string; about?: string; big: string; unit: string; small: string; how?: How; /** The list it leads to (`names.ts`). */ to: string};

const n = (value: number) => value.toLocaleString('en');
const of = (value: number, one: string, many: string) => `${n(value)} ${value === 1 ? one : many}`;
const longDay = (day: string) => new Date(`${day}T00:00:00Z`).toLocaleDateString('en-GB', {day: 'numeric', month: 'long', timeZone: 'UTC'});

/** The days counted, both ends in: "24 to 30 December", "28 December to 3 January". */
export const daysSaid = (from: string, to: string) =>
  from === to ? longDay(to) : `${from.slice(0, 7) === to.slice(0, 7) ? Number(from.slice(8)) : longDay(from)} to ${longDay(to)}`;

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

function work(p: Period, changes: number): Box {
  const alone = p.without_card === p.tasks ? 'without a question to you' : p.without_card ? `${n(p.without_card)} without a question to you` : '';
  return {
    name: 'Work done', to: 'tasks', big: n(p.tasks), unit: p.tasks === 1 ? 'task finished' : 'tasks finished',
    small: [alone, changes ? `${of(changes, 'change', 'changes')} merged` : ''].filter(Boolean).join(', '),
  };
}

function decisions({product, unnamed}: NonNullable<Period['decisions']>): Box {
  return {
    name: 'Your decisions', to: 'decisions', big: n(product), unit: 'about the product', small: 'what to build and how it looks',
    how: unnamed ? {title: `At least ${n(product)}`, facts: [[`We cannot tell what ${of(unnamed, 'more answer of yours is', 'more answers of yours are')} about.`, '']]} : undefined,
  };
}

/** All rows of a list, those the hub left out too. */
const all = (field: Field, list: 'changes' | 'questions') => field[list].length + (field.left_out?.[list] ?? 0);

/** `to`: a list, or `tokens`, that view of the squares; absent where nothing below says more. */
export type Small = {text: string; to?: string};
export type Overview = {boxes: Box[]; row: Small[]};

/** The boxes and the row of the days of `field`; null from a hub that does not count them. */
export function overviewOf(did: Did, field: Field, disk: Told | null): Overview | null {
  const p = did.kinds?.periods.find(period => period.days === 7);
  if (!did.kinds || !p) return null;
  const open = did.kinds.goals_open;
  const asked = all(field, 'questions');
  const bytes = (disk?.measured?.cuts ?? []).filter(c => c.day >= field.from && c.day <= field.to).reduce((sum, c) => sum + c.bytes, 0);
  const [freed, unit] = size(bytes).split(' ');
  // As beside the time saved: the disk was measured for fewer days than the box is about.
  const measured = disk?.measured?.since?.slice(0, 10);
  const late = measured && measured > field.from ? ` since ${longDay(measured)}` : '';
  const boxes: (Box | false | undefined)[] = [
    p.saved && time(p.saved),
    p.settled.all > 0 && {name: 'Attention saved', to: 'settled', big: n(p.settled.all), unit: `${p.settled.all === 1 ? 'question' : 'questions'} settled without you`, small: asked ? `${n(asked)} came to you` : ''},
    bytes > 0 && {name: 'Space freed', to: 'folders', big: freed, unit: `${unit}${late}`, small: p.folders ? `${of(p.folders, 'agent’s folder', 'agents’ folders')} and other leftovers` : ''},
    p.tasks > 0 && work(p, all(field, 'changes')),
    p.decisions && p.decisions.product > 0 && decisions(p.decisions),
    p.goals_reached > 0 ? {name: 'Goals', to: 'goals', big: n(p.goals_reached), unit: 'reached', small: open ? `${n(open)} open` : ''}
      : open > 0 && {name: 'Goals', to: 'goals', big: n(open), unit: 'open', small: 'none reached in these days'},
  ];
  const tokens = field.tokens.total.output;
  const row: (Small | false)[] = [
    tokens > 0 && {text: `${count(tokens)} tokens written`, to: 'tokens'},
    p.closed > 0 && {text: `${of(p.closed, 'agent', 'agents')} closed`},
    p.hung.all > 0 && {text: `${of(p.hung.all, 'hung command', 'hung commands')} ended`},
    p.sent_back.all > 0 && {text: `${of(p.sent_back.all, 'change', 'changes')} sent back`, to: 'back'},
    p.handed > 0 && {text: `${of(p.handed, 'handover', 'handovers')} to a new agent`},
  ];
  return {boxes: boxes.filter(box => !!box), row: row.filter(small => !!small)};
}
