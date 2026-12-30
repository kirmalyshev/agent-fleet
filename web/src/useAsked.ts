// `/stats` and `/flow` read the hub's whole log. Nothing waits for them, each is asked only while
// a tab that shows it is open, never twice at once, and no more often than `everyMs`.
import {useEffect, useState} from 'react';
import {ANSWER, TOKEN, load, save} from './storage.ts';

const TICK_MS = 3000;
/** A request that hangs must not keep the next one from being made. */
const ANSWER_MS = 120_000;
type Kept = {data: unknown; at: number; readAt: number; isBusy: boolean; isSettled: boolean; isOld?: boolean; error?: string; status?: number; listeners: Set<() => void>};
const kept = new Map<string, Kept>();

const storedAs = (path: string) => ANSWER + path;

/** The answer a load before left in this browser, and when it was asked for. It is taken out: one
 * of an older hub whose shape this page cannot draw must not break every load. The hub's next
 * answer puts it back. */
function stored(path: string): Pick<Kept, 'data' | 'readAt' | 'isOld'> | null {
  const text = load(storedAs(path));
  if (text === null) return null;
  save(storedAs(path), null);
  try {
    const {data, at} = JSON.parse(text) as {data: unknown; at: number};
    return {data, readAt: at, isOld: true};
  } catch {
    return null;
  }
}

function entryOf(path: string, token: string, isStored: boolean): Kept {
  const key = `${token} ${path}`;
  let entry = kept.get(key);
  if (!entry) kept.set(key, (entry = {data: null, at: 0, readAt: 0, isBusy: false, isSettled: false, listeners: new Set(), ...(isStored ? stored(path) : null)}));
  return entry;
}

/** Asks `path` now and at every tick, until the answer of this is called. */
function watch(mine: Kept, path: string, token: string, everyMs: number, isStored: boolean, redraw: () => void, drops = false): () => void {
  mine.listeners.add(redraw);
  const ask = async () => {
    if (mine.isBusy || Date.now() - mine.at < everyMs) return;
    mine.isBusy = true;
    mine.at = Date.now();
    // What the last answer said stands until this one is there: another path's answer draws
    // the page meanwhile.
    let isRefused = false;
    try {
      const reply = await fetch(path, {headers: {Authorization: `Bearer ${token}`}, cache: 'no-store', signal: AbortSignal.timeout(ANSWER_MS)});
      if (!reply.ok) {
        isRefused = true;
        mine.status = reply.status;
        mine.error = ((await reply.json().catch(() => ({}))) as {error?: string}).error;
        // No old answer stands without a sign, where the caller shows the reason instead.
        if (drops) mine.data = null;
        // A hub that will not give it, not one that is down: what was stored is not its answer.
        if (isStored && reply.status < 500) {
          mine.data = null;
          mine.isOld = false;
          save(storedAs(path), null);
        }
        throw new Error();
      }
      const asked = mine.at;
      mine.data = await reply.json();
      mine.error = mine.status = undefined;
      mine.readAt = asked;
      mine.isOld = false;
      // Not after a sign-out that came while the hub was answering.
      if (isStored && load(TOKEN) === token) save(storedAs(path), JSON.stringify({data: mine.data, at: asked}));
    } catch {
      if (!isRefused) mine.error = mine.status = undefined;
      // Asked again at the next tick; what was there stays.
      mine.at = 0;
    } finally {
      mine.isBusy = false;
      mine.isSettled = true;
      mine.listeners.forEach(listener => listener());
    }
  };
  void ask();
  const timer = setInterval(() => void ask(), TICK_MS);
  return () => {
    mine.listeners.delete(redraw);
    clearInterval(timer);
  };
}

/** The last answer for `path`, or null until the first one lands. With `isStored`, a load of the
 * page starts from the answer the last one had (#2572). */
export function useAsked<T>(path: string, token: string, everyMs: number, isWanted = true, isStored = false, drops = false): T | null {
  const mine = entryOf(path, token, isStored);
  const [, setSeen] = useState(0);
  useEffect(() => {
    if (!isWanted) return;
    return watch(mine, path, token, everyMs, isStored, () => setSeen(n => n + 1), drops);
  }, [mine, path, token, everyMs, isWanted, isStored, drops]);
  return mine.data as T | null;
}

/** As `useAsked`, of as many paths as there are: each is asked and answered on its own. `drops`
 * (here and there): an answer the hub refuses takes the one before it away. */
export function useAskedEach<T>(paths: string[], token: string, everyMs: number, drops = false): (T | null)[] {
  const [, setSeen] = useState(0);
  const all = paths.join('\n');
  useEffect(() => {
    const redraw = () => setSeen(n => n + 1);
    const stops = (all ? all.split('\n') : []).map(path => watch(entryOf(path, token, false), path, token, everyMs, false, redraw, drops));
    return () => stops.forEach(stop => stop());
  }, [all, token, everyMs, drops]);
  return paths.map(path => entryOf(path, token, false).data as T | null);
}

/** `path` is asked again at the next tick: a press has just changed what it says. */
export function askSoon(path: string, token: string) {
  const entry = kept.get(`${token} ${path}`);
  if (entry) entry.at = 0;
}

/** Whether `path` has answered or failed once: `useAsked` gives null before, and for a failure. */
export const isSettled = (path: string, token: string): boolean => kept.get(`${token} ${path}`)?.isSettled ?? false;

/** When what `useAsked` holds was asked for. */
export const readAt = (path: string, token: string): number => kept.get(`${token} ${path}`)?.readAt ?? 0;

/** When what `useAsked` holds from a load before was asked for; 0 once the hub has answered. */
export const oldSince = (path: string, token: string): number => {
  const entry = kept.get(`${token} ${path}`);
  return entry?.isOld ? entry.readAt : 0;
};

/** The hub's words for the last request of `path` it refused. */
export const askError = (path: string, token: string): string | undefined => kept.get(`${token} ${path}`)?.error;

/** The status of the last request of `path` the hub refused; none when it gave no answer. */
export const askStatus = (path: string, token: string): number | undefined => kept.get(`${token} ${path}`)?.status;
