// What the Stats page draws (#2573): the rows of `GET /did/field` and `GET /disk`, made into the
// squares of one view. What the hub does not say stays unsaid: no team, title or text is guessed.
import type {Told} from './freed.ts';
import {webUrl} from './inbox.ts';
import {shortName} from './panes.ts';
import {count} from './tokens.ts';

export type Spent = {output: number; price?: string};
export type Split = Spent & {name?: string; models: (Spent & {model: string})[]};
export type Field = {
  from: string;
  to: string;
  /** The first day each list is counted from. */
  since: {changes?: string | null; questions?: string | null; tokens?: string | null};
  changes: {repo: string; pr: number; at: string; title?: string; task_title?: string; team?: string; sent_back: boolean}[];
  questions: {id: string; at: string; by: string; project: string; team?: string; text?: string}[];
  firsts: {task: string; title: string; url?: string; team?: string; minutes: number}[];
  tokens: {total: Spent; cells: {day: string; team?: string; project?: string; output: number}[]; teams: Split[]; projects: Split[]; rates?: Record<string, number>};
  left_out?: Record<string, number>;
};

export type View = 'work' | 'questions' | 'tokens' | 'disk';
export type By = 'team' | 'project';
/** `short` for a phone, where a longer label is cut. */
export const VIEWS: {view: View; label: string; short?: string; unit: number; one: string}[] = [
  {view: 'work', label: 'Work done', short: 'Work', unit: 1, one: 'One square is one change.'},
  {view: 'questions', label: 'Questions', short: 'Asked', unit: 1, one: 'One square is one question to you.'},
  {view: 'tokens', label: 'Tokens', unit: 100_000, one: 'One square is 100,000 tokens.'},
  {view: 'disk', label: 'Disk', unit: 1e9, one: 'One square is 1 GB.'},
];

/** One thing counted: a change, a question, or an amount of tokens or bytes. */
export type Item = {day: string; team?: string; project?: string; n: number; title: string; url?: string};

const repoName = (repo: string) => repo.slice(repo.indexOf('/') + 1);
const clock = (at: string) => `${at.slice(11, 16)} UTC`;

export function itemsOf(field: Field, disk: Told | null): Record<View, Item[]> {
  const within = (day: string) => day >= field.from && day <= field.to;
  return {
    work: field.changes.map(c => ({
      day: c.at.slice(0, 10), team: c.team, project: repoName(c.repo), n: 1,
      // The change's own title, else the task it was for, else its number alone.
      title: `${repoName(c.repo)} #${c.pr}${c.title ? `: ${c.title}` : c.task_title ? `, for: ${c.task_title}` : ''}`,
      url: `https://github.com/${c.repo}/pull/${c.pr}`,
    })),
    questions: field.questions.map(q => ({
      day: q.at.slice(0, 10), team: q.team, project: q.project, n: 1,
      title: q.text ?? `Asked by ${shortName(q.by)} at ${clock(q.at)}. Its text is no longer kept.`,
      url: q.text === undefined ? undefined : `#inbox/${encodeURIComponent(q.id)}`,
    })),
    tokens: field.tokens.cells.map(c => ({day: c.day, team: c.team, project: c.project, n: c.output, title: ''})),
    disk: (disk?.measured?.cuts ?? []).filter(c => within(c.day)).map(c => ({day: c.day, project: c.repo === null ? undefined : repoName(c.repo), n: c.bytes, title: ''})),
  };
}

export const total = (items: Item[]) => items.reduce((n, i) => n + i.n, 0);

/** A view's amount in its unit, as short as a day's label. */
export function show(view: View, n: number): string {
  if (view === 'tokens') return count(n);
  // Something cleared, however little, never reads as nothing.
  if (view === 'disk' && n > 0 && n < 5e7) return '<0.1 GB';
  if (view === 'disk') return `${n >= 1e10 ? Math.round(n / 1e9) : (n / 1e9).toFixed(1).replace(/\.0$/, '')} GB`;
  return n.toLocaleString('en');
}
/** The same with its unit, for a reader. */
export const said = (view: View, n: number): string =>
  view === 'work' ? `${show(view, n)} ${n === 1 ? 'change' : 'changes'}`
    : view === 'questions' ? `${show(view, n)} ${n === 1 ? 'question' : 'questions'}`
      : view === 'tokens' ? `${show(view, n)} tokens` : show(view, n);

/** Named apart; the rest are one grey, what nothing says another. */
const NAMED = 5;
const COLORS = ['indigo', 'orange', 'teal', 'pink', 'green', 'cyan', 'purple', 'red', 'brown', 'blue'].map(name => `var(--color-data-categorical-${name})`);
const OTHER = 'var(--color-data-neutral)';
// Fainter than the rest's grey, so the two are told apart.
const UNKNOWN = 'color-mix(in srgb, var(--color-data-neutral) 40%, transparent)';

function largest(items: Item[], by: By): string[] {
  const all = new Map<string, number>();
  for (const i of items) if (i[by] !== undefined) all.set(i[by], (all.get(i[by]) ?? 0) + i.n);
  return [...all].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0])).slice(0, NAMED).map(([name]) => name);
}

/**
 * One colour a name, the same in every view, and no two names drawn in one view alike. There are
 * more names than colours, so names of different views may share one: the name with the most
 * colours already taken beside it is coloured next, with the least used of the rest.
 */
export function colorsOf(all: Record<View, Item[]>, by: By): Map<string, string> {
  const views = VIEWS.map(v => largest(all[v.view], by));
  const beside = new Map(views.flat().map(name => [name, new Set(views.filter(v => v.includes(name)).flat())]));
  const colors = new Map<string, string>();
  const taken = (name: string) => new Set([...beside.get(name)!].flatMap(other => colors.get(other) ?? []));
  const uses = (color: string) => [...colors.values()].filter(c => c === color).length;
  while (colors.size < beside.size) {
    const [name] = [...beside.keys()].filter(n => !colors.has(n)).sort((a, b) => taken(b).size - taken(a).size || beside.get(b)!.size - beside.get(a)!.size);
    const not = taken(name);
    colors.set(name, COLORS.filter(c => !not.has(c)).sort((a, b) => uses(a) - uses(b))[0] ?? COLORS[0]);
  }
  return colors;
}

export type Group = {name: string; color: string; total: number; items: Item[]; key?: string};

/** The view's items by the largest names, then the rest, then what has no name. */
export function groupsOf(items: Item[], by: By, colors: Map<string, string>): Group[] {
  const named = largest(items, by);
  const group = (name: string, color: string, of: Item[], key?: string): Group => ({name, color, items: of, total: total(of), key});
  return [
    ...named.map(name => group(name, colors.get(name)!, items.filter(i => i[by] === name), name)),
    group(by === 'team' ? 'other teams' : 'other projects', OTHER, items.filter(i => i[by] !== undefined && !named.includes(i[by]!))),
    group(by === 'team' ? 'team not recorded' : 'project not recorded', UNKNOWN, items.filter(i => i[by] === undefined)),
  ].filter(g => g.total > 0);
}

/** What of the page shows only the last `days`: the squares and as many tiles as are drawn. */
export const partSaid = (tiles: number, days: number): string => {
  const boxes = tiles === 0 ? '' : tiles === 1 ? ' and the box under them' : ` and the ${tiles === 3 ? 'three' : 'two'} boxes under them`;
  return `The squares${boxes} show the last ${days} days.`;
};

/** The days of the period a kind is held for: one before its first day is not a day with nothing. */
export const heldDays = (field: Field, since?: string | null): string[] => daysOf(field.from, field.to).filter(day => !since || day >= since);

export function daysOf(from: string, to: string): string[] {
  const days = [];
  for (let at = Date.parse(from); at <= Date.parse(to); at += 86_400_000) days.push(new Date(at).toISOString().slice(0, 10));
  return days;
}

export type Mark = {group: number; day: string; title: string; url?: string};

/** A day's squares, a colour beside its own. A token or disk square is a fixed amount of one. */
export function marksOf(view: View, day: string, groups: Group[]): Mark[] {
  const {unit} = VIEWS.find(v => v.view === view)!;
  return groups.flatMap((g, group) => {
    const items = g.items.filter(i => i.day === day);
    if (view === 'work' || view === 'questions') return items.map(i => ({group, day, title: i.title, url: i.url}));
    return Array.from({length: Math.round(total(items) / unit)}, () => ({group, day, title: `${said(view, unit)}, ${g.name}`}));
  });
}

/** The day's amounts by group, in words. */
export const shapeOf = (view: View, day: string, groups: Group[]): string =>
  groups.flatMap(g => {
    const n = total(g.items.filter(i => i.day === day));
    return n ? [`${g.name} ${show(view, n)}`] : [];
  }).join(', ');

export const duration = (min: number): string =>
  min < 100 ? `${min} min` : min < 2880 ? `${(min / 60).toFixed(1).replace(/\.0$/, '')} hours` : `${Math.round(min / 1440)} days`;

export type Example = {name: string; note: string; url?: string};
export type Tile = {title: string; big: string; said: string; better?: string; examples: Example[]};

/** The share of `teams`' output on models that list below the dearest one used; null without two. */
function cheaperOf(splits: Split[], rates: Record<string, number>): {share: (s: Split) => number; all: number} | null {
  const used = [...new Set(splits.flatMap(s => s.models.filter(m => m.output > 0 && m.model in rates).map(m => rates[m.model])))];
  if (used.length < 2) return null;
  const top = Math.max(...used);
  const cheap = (models: Split['models']) => models.filter(m => rates[m.model] < top).reduce((n, m) => n + m.output, 0);
  const output = splits.reduce((n, s) => n + s.output, 0);
  return {share: s => (s.output ? cheap(s.models) / s.output : 0), all: output ? splits.reduce((n, s) => n + cheap(s.models), 0) / output : 0};
}
/** Never "100%" while something is left. */
const percent = (share: number) => (share >= 0.995 && share < 1 ? 'over 99%' : `${Math.round(100 * share)}%`);
/** Above nine in ten it is a percentage: "10 in 10" would say that nothing is left. */
const inTen = (share: number): [big: string, of: string] => (share > 0.9 ? [percent(share), 'of the tokens'] : [`${Math.round(10 * share)} in 10`, 'tokens']);

/** What the three tiles say. One whose examples cannot be shown is left out. */
export function tilesOf(field: Field): Tile[] {
  const work = itemsOf(field, null).work;
  const back = field.changes.flatMap((c, i) => (c.sent_back ? [{change: c, item: work[i]}] : []));
  const tiles: Tile[] = [];
  if (back.length) {
    const teams = new Map<string, number>();
    for (const b of back) if (b.change.team) teams.set(b.change.team, (teams.get(b.change.team) ?? 0) + 1);
    const [most] = [...teams].sort((a, b) => b[1] - a[1]);
    tiles.push({
      title: 'Sent back', big: back.length.toLocaleString('en'),
      said: `${back.length === 1 ? 'change was' : 'changes were'} sent back by a second agent and corrected before ${back.length === 1 ? 'it was' : 'they were'} merged.`,
      better: most && `${most[0]} had the most sent back: ${most[1]} of its ${field.changes.filter(c => c.team === most[0]).length} changes.`,
      examples: back.map(b => ({name: b.item.title, note: b.change.team ?? 'team not recorded', url: b.item.url})),
    });
  }
  const firsts = field.firsts;
  if (firsts.length) {
    const sorted = [...firsts].sort((a, b) => b.minutes - a.minutes);
    const slow = sorted.filter(f => f.minutes >= 1440).length;
    tiles.push({
      title: 'Time', big: duration(sorted[Math.floor(sorted.length / 2)].minutes),
      said: 'Half of the tasks had their first change merged within this time of being written down.',
      better: slow ? `${slow} ${slow === 1 ? 'task' : 'tasks'} took a day or more; the longest, ${duration(sorted[0].minutes)}.` : undefined,
      examples: sorted.map(f => ({name: f.title, note: duration(f.minutes), url: webUrl(f.url) ? f.url : undefined})),
    });
  }
  const {teams, rates} = field.tokens;
  const cheaper = rates && cheaperOf(teams, rates);
  if (cheaper) {
    const least = teams.filter(t => t.name !== undefined).sort((a, b) => b.output * (1 - cheaper.share(b)) - a.output * (1 - cheaper.share(a)))[0];
    const [big, of] = inTen(cheaper.all);
    tiles.push({
      title: 'Tokens', big,
      said: `${of} were written by a cheaper model than the dearest one used.`,
      better: least && `${least.name} wrote the most with the dearest model: ${count(Math.round(least.output * (1 - cheaper.share(least))))} tokens.`,
      examples: teams.map(t => ({name: t.name ?? 'team not recorded', note: `${percent(cheaper.share(t))} from a cheaper model, of ${count(t.output)}`})),
    });
  }
  return tiles;
}
