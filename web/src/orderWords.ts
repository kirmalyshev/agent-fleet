// The sentences of "In order" (#3299): where a goal stands, and what a wait ends with. No DOM
// here. The hub says what and when; every time is said in the reader's own zone.
import type {Holds, OrderedGoal, Wait, SameWaits, Way, Work} from './goals.ts';
import {plural, short} from './goalsView.ts';
import {sinceDay} from './needs.ts';

const DAY = 86_400_000;

const dayOf = (at: string, now: number) => {
  const isThisYear = new Date(at).getFullYear() === new Date(now).getFullYear();
  return new Date(at).toLocaleDateString('en-GB', {day: 'numeric', month: 'long', ...(!isThisYear && Date.parse(at) - now > 300 * DAY && {year: 'numeric'})});
};

/** "today, 21:00", "tomorrow, 00:27", "4 January, 21:00", and further off only the day. */
export function when(at: string, now: number): string {
  const is = (ms: number) => new Date(at).toDateString() === new Date(ms).toDateString();
  const next = new Date(now);
  next.setDate(next.getDate() + 1);
  const day = is(now) ? 'today' : is(next.getTime()) ? 'tomorrow' : dayOf(at, now);
  const isNear = Math.abs(Date.parse(at) - now) < 3 * DAY;
  return isNear ? `${day}, ${new Date(at).toLocaleTimeString('en-GB', {hour: '2-digit', minute: '2-digit'})}` : day;
}
/** The same after a verb: "on 4 January", but "tomorrow". */
const onDay = (at: string, now: number) => when(at, now).replace(/^(?=\d)/, 'on ');

/** Each day once, the first first: "3 and 4 January", "2 to 5 January", "30 December to 2 January". */
export function days(all: string[], now: number, joint = 'to'): string {
  const said = [...new Set([...all].sort((a, b) => Date.parse(a) - Date.parse(b)).map(at => dayOf(at, now)))];
  const [first, last] = [said[0]!, said.at(-1)!];
  if (first === last) return first;
  const [day, ...month] = first.split(' ');
  return `${last.endsWith(` ${month.join(' ')}`) ? day : first} ${said.length === 2 ? 'and' : joint} ${last}`;
}

const upper = (words: string) => words.replace(/^./u, c => c.toUpperCase());
const stop = (words: string) => (/[.!?…]$/.test(words) ? words : `${words}.`);

/** A goal's line: `head` in its colour, `rest` after it. */
export function stands(holds: Holds, now: number): {tone: 'moves' | 'still'; head: string; rest: string} {
  const {line, text, since, until, rest} = holds;
  const isAhead = !!until && Date.parse(until) > now;
  const tail = `${since && !isAhead ? `, ${sinceDay(since, now)}` : ''}${rest ? `: ${rest}` : ''}`;
  if (line === 'paused') return {tone: 'still', head: text, rest: stop(tail)};
  const said = stop(`${text.replace(/^(1 agent|\d+ agents) at work$/, (_, who: string) => `${who} ${who === '1 agent' ? 'is' : 'are'} at work`)}${tail}`);
  if (line === 'moves') return {tone: 'moves', head: 'Moves.', rest: ` ${said}`};
  return isAhead ? {tone: 'still', head: 'Stands still', rest: ` until ${when(until, now)}. ${said}`} : {tone: 'still', head: 'Stands still.', rest: ` ${said}`};
}

const TIME = 'days that must pass first';
/** What is waited for outside: its owner as it was typed. */
const thing = (w: SameWaits) => w.who || TIME;
export const thingHead = (w: SameWaits) => upper(thing(w));

/** The bar with the person's own steps as theirs: the hub counts those as held. */
export const withSteps = (way: Way, steps: number): Way => {
  const n = Math.min(steps, way.held);
  return {...way, held: way.held - n, yours: way.yours + n};
};

/** What `outside` holds of one goal. */
export const ofGoal = (outside: SameWaits[], goal: string): SameWaits[] =>
  outside.map(w => ({...w, tasks: w.tasks.filter(t => t.goal === goal)})).filter(w => w.tasks.length);

/** "the bank, since 31 December, and 3 more." */
export function outsideLine(of: SameWaits[], now: number): string {
  const [first] = of;
  const {since, until, past} = first!.tasks[0]!;
  const at = first!.kind === 'time' && until && !past ? `, until ${when(until, now)}` : since ? `, ${sinceDay(since, now)}` : '';
  return `${thing(first!)}${at}${of.length > 1 ? `, and ${of.length - 1} more` : ''}.`;
}

/** "8 things hold 19 tasks". */
export function outsideSum(outside: SameWaits[]): string {
  const tasks = outside.reduce((n, w) => n + w.tasks.length, 0);
  return `${plural(outside.length, 'thing')} ${outside.length === 1 ? 'holds' : 'hold'} ${plural(tasks, 'task')}`;
}

/** How a wait outside ends. `isLost`: no day is set, so nobody will look. */
export function ending(kind: SameWaits['kind'], {until, past, ends, looks}: Wait, now: number): {says: string; isLost: boolean} {
  const words = ends ? `Until ${stop(ends.replace(/^until\s+/i, ''))}` : '';
  if (!until) return {says: words, isLost: true};
  const on = onDay(until, now);
  const who = looks ?? 'Its agent';
  if (kind !== 'time') return {says: [`${who} ${past ? 'was to look' : 'looks'} again ${on}.`, words].filter(Boolean).join(' '), isLost: false};
  // Only here is there nothing to do: it ends by itself, and the day is recorded.
  return {says: past ? `Was to end ${on}, and is still held.` : `Ends by itself ${on}. Then ${who} looks. Nothing for you to do.`, isLost: false};
}

/** The same over all goals, for several tasks. */
export function endings(w: SameWaits, now: number): {says: string; isLost: boolean} {
  if (w.tasks.length === 1) return ending(w.kind, w.tasks[0]!, now);
  const ahead = w.tasks.filter(t => t.until && !t.past).map(t => t.until!);
  const past = w.tasks.filter(t => t.past).length;
  const none = w.tasks.filter(t => !t.until).length;
  if (none === w.tasks.length) return {says: '', isLost: true};
  const left = [past && `${past} past ${past === 1 ? 'its' : 'their'} date`, none && `${none} with no day`].filter(Boolean).join(', ');
  if (!ahead.length) return {says: `${upper(left)}.`, isLost: false};
  const span = days(ahead, now);
  if (w.kind !== 'time') return {says: `Looked at again on ${span}${left && `, ${left}`}.`, isLost: false};
  return {says: `End by themselves on ${span}${left ? `, ${left}.` : '. Nothing for you to do.'}`, isLost: false};
}

/** Rows with one reason: one row, or a counted line that opens. `note`: said over them. */
export type Lines = {key: string; /** After the count. */ says: string; note?: {agent: string; says: string}; rows: {id: string; title: string; says?: string}[]};

/** `asked`: the tasks with an open card on top. An answer just given is not at the hub yet. */
export function workLines(work: Work[], asked: ReadonlySet<string>): Lines[] {
  const row = (t: Work, says?: string) => ({id: t.id, title: t.title, says});
  const name = (t: Work) => (t.agent ? short(t.agent) : 'its agent');
  const of = (does: Work['does']) => work.filter(t => t.does === does);
  const shared = new Map<string, Work[]>();
  for (const t of of('shared')) shared.set(t.agent ?? '', [...(shared.get(t.agent ?? '') ?? []), t]);
  const single = (t: Work, says: string): Lines => ({key: t.id, says: '', rows: [row(t, says)]});
  const many = (does: Work['does'], one: (t: Work) => string, says: string): Lines[] => (of(does).length ? [{key: does, says, rows: of(does).map(t => row(t, one(t)))}] : []);
  return [
    ...of('works').map(t => single(t, `${name(t)} is at work`)),
    ...[...shared].map(([agent, tasks]): Lines => {
      if (tasks.length === 1) return single(tasks[0]!, `${name(tasks[0]!)} is at work, on this or another of its ${tasks[0]!.of}`);
      const has = tasks.length === work.length ? `all ${tasks.length}` : `${tasks.length} of them`;
      return {key: `shared ${agent}`, says: '', note: {agent, says: `has ${has} and is at work. Which one it does now is not recorded.`}, rows: tasks.map(t => row(t))};
    }),
    ...of('asks').map(t => (asked.has(t.id) ? single(t, 'waits for your answer') : {key: t.id, says: '', rows: [row(t)]})),
    ...many('rests', t => `${name(t)} rests at this moment`, 'have an agent that rests at this moment'),
    ...many('handed', () => 'handed in, waits for the merge', 'are handed in and wait for the merge'),
    ...many('nobody', () => 'its agent is gone', 'have an agent that is gone'),
  ];
}

export function ownLines(own: SameWaits[], now: number): Lines[] {
  const until = (t: Wait) => (t.until ? `, until ${when(t.until, now)}` : t.ends ? `, until ${t.ends.replace(/^until\s+/i, '')}` : '');
  const says = (w: SameWaits, t: Wait) => {
    if (w.kind === 'task') return `after “${t.after}”`;
    if (w.kind === 'failed') return 'failed';
    return `${w.kind === 'who' ? `for ${w.who}` : 'not said for whom'}${until(t)}`;
  };
  const row = (w: SameWaits, t: Wait) => ({id: t.id, title: t.title, says: says(w, t)});
  const past = own.flatMap(w => w.tasks.filter(t => t.past).map(t => ({id: t.id, title: t.title, says: `${w.who ? `for ${w.who}, ` : ''}past its date, ${dayOf(t.until!, now)}, and still held`})));
  const left = own.map(w => ({...w, tasks: w.tasks.filter(t => !t.past)})).filter(w => w.tasks.length);
  const line = (w: SameWaits): Lines => {
    const ends = w.tasks.flatMap(t => t.until ?? []);
    const many = {task: 'wait for another task', failed: 'failed', 'not-said': 'wait, not said for whom'}[w.kind as string] ?? `wait for ${w.who}`;
    return {key: `${w.kind} ${w.who ?? ''}`, says: `${many}${ends.length ? `, ${days(ends, now)}` : ''}`, rows: w.tasks.map(t => row(w, t))};
  };
  return [...(past.length ? [{key: 'past', says: 'are past their date and still held', rows: past}] : []), ...left.map(line)];
}

/** Every word of a goal's tasks the filter reads. */
export const taskWords = (goal: OrderedGoal, outside: SameWaits[]): string[] => [...goal.free, ...goal.begun, ...(goal.work ?? []), ...[...(goal.own ?? []), ...ofGoal(outside, goal.id)].flatMap(w => w.tasks)].map(t => t.title);
