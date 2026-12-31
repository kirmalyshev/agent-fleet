// `/board?since=` (#3117, docs/PROTOCOL.md "Only what changed"): the held board and the hub's changes
// make the next one. Nothing is changed in place, and what did not change stays the same object.

/** A JSON object. Its keys are never written by assignment: `__proto__` would be lost. */
type Json = Record<string, unknown>;
export type Change = {at: string[]; set?: Json; gone?: string[]; order?: string[]};
export type Delta = {now?: string; since: string; delta: Change[]; whole?: Json};

/** How many keys name an entry at most, as in the hub: `state`, `tasks`, `task:p/1`. */
const DEPTH = 3;
/** What the hub takes of the names (`src/hub/differs.rs`), and one more, so that it can say so. */
const MOST_NAMES = 21;
const MOST_CHARS = 120;

const isObject = (value: unknown): value is Json => typeof value === 'object' && value !== null && !Array.isArray(value);
export const isDelta = (answer: object): answer is Delta => 'delta' in answer && Array.isArray(answer.delta);

/** The changes do not fit the held board; `entry` names where. */
class Misfit extends Error {
  entry: string;
  constructor(entry: string) {
    super(`The changes do not fit at ${entry}.`);
    this.entry = entry;
  }
}

/** By code points, as the hub's keys ascend; `<` goes by UTF-16 units. */
function byCodePoints(a: string, b: string): number {
  const [one, other] = [[...a], [...b]];
  for (let i = 0; i < one.length && i < other.length; i++) {
    const less = one[i]!.codePointAt(0)! - other[i]!.codePointAt(0)!;
    if (less) return less;
  }
  return one.length - other.length;
}

function changed(object: Json, {at, set = {}, gone = [], order}: Change): Json {
  const entries = new Map(Object.entries(object));
  // The hub may name a key that came and went between two boards of this page.
  for (const key of gone) entries.delete(key);
  const had = entries.size;
  for (const [key, value] of Object.entries(set)) entries.set(key, value);
  if (order) {
    if (order.length !== entries.size || !order.every(key => entries.has(key))) throw new Misfit(nameOf([...at, ':order']));
    return Object.fromEntries(order.map(key => [key, entries.get(key)]));
  }
  const all = [...entries];
  return Object.fromEntries(entries.size > had ? all.sort(([a], [b]) => byCodePoints(a, b)) : all);
}

/** `object` with `change` made `depth` keys down its way. */
function within(object: unknown, change: Change, depth = 0): Json {
  if (!isObject(object)) throw new Misfit(nameOf(change.at.slice(0, depth)));
  if (depth === change.at.length) return changed(object, change);
  const key = change.at[depth]!;
  if (!Object.hasOwn(object, key)) throw new Misfit(nameOf(change.at.slice(0, depth + 1)));
  const inner = within(object[key], change, depth + 1);
  return Object.fromEntries(Object.entries(object).map(([k, value]) => [k, k === key ? inner : value]));
}

/** `held`, exactly as the hub sent it or as this made it, with the hub's changes; itself when there are none. */
export function merge<T extends object>(held: T, {delta, now}: Delta): T {
  if (!delta.length) return held;
  const board = delta.reduce<Json>((board, change) => within(board, change), held as Json);
  return ('now' in board ? {...board, now} : board) as T;
}

const nameOf = (at: string[]) => at.join('/') || 'board';

/** The entries in which the two boards differ, by name and never with what is in them; `now` is no part of a board. */
export function differing(merged: object, whole: object): string[] {
  const names: string[] = [];
  const look = (a: unknown, b: unknown, at: string[]) => {
    if (at.length === DEPTH || !isObject(a) || !isObject(b)) {
      // Both come from `JSON.parse`, so equal ones are written the same.
      if (JSON.stringify(a) !== JSON.stringify(b)) names.push(nameOf(at));
      return;
    }
    // JavaScript puts keys that are whole numbers first by itself, on both sides alike.
    const [mine, theirs] = [a, b].map(o => Object.keys(o).filter(key => at.length || key !== 'now')) as [string[], string[]];
    const before = names.length;
    for (const key of new Set([...mine, ...theirs])) {
      if (Object.hasOwn(a, key) && Object.hasOwn(b, key)) look(a[key], b[key], [...at, key]);
      else names.push(nameOf([...at, key]));
    }
    if (names.length === before && mine.some((key, i) => key !== theirs[i])) names.push(nameOf([...at, ':order']));
  };
  look(merged, whole, []);
  return names;
}

/** An `ETag` without its marks, as the hub compares it. */
const bare = (etag: string) => etag.replace(/^W\//, '').replaceAll('"', '');

/**
 * The board after `answer`, for a page that holds `held` under `etag`, and the entries that are `wrong` in the one merged here. With any, the
 * board is the hub's own `whole`, or null when that has to be asked for.
 */
export function next<T extends object>(held: T | null, etag: string | null, answer: Delta): {board: T | null; wrong: string[]} {
  const whole = answer.whole ? ({now: answer.now, ...answer.whole} as unknown as T) : null;
  try {
    if (!held) throw new Misfit('board');
    // Changes of another board than this one.
    if (bare(answer.since) !== bare(etag ?? '')) throw new Misfit('since');
    const merged = merge(held, answer);
    const wrong = whole ? differing(merged, whole) : [];
    return {board: wrong.length ? whole : merged, wrong};
  } catch (error) {
    return {board: whole, wrong: [error instanceof Misfit ? error.entry : 'board']};
  }
}

/** Whether this page asks for changes: not after a board of its own making was wrong, until it is loaded again. */
let isTrusted = true;
export const asksForChanges = () => isTrusted;

/** No more changes on this page, and the hub hears once which entries differ. Whether it did changes nothing here. */
export function distrust(token: string, names: string[]) {
  if (!isTrusted) return;
  isTrusted = false;
  const page = document.querySelector<HTMLMetaElement>('meta[name="board-page"]')?.content ?? '';
  // By characters: half of a pair is no text to the hub, and it would refuse them all.
  const body = JSON.stringify({page, names: names.slice(0, MOST_NAMES).map(name => [...name].slice(0, MOST_CHARS).join(''))});
  fetch('/board/differs', {method: 'POST', headers: {Authorization: `Bearer ${token}`, 'Content-Type': 'application/json'}, body, signal: AbortSignal.timeout(30_000)}).catch(() => {});
}
