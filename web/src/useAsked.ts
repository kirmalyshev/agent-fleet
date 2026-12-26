// `/stats` and `/flow` read the hub's whole log. Nothing waits for them, each is asked only while
// a tab that shows it is open, never twice at once, and no more often than `everyMs`.
import {useEffect, useState} from 'react';

const TICK_MS = 3000;
/** A request that hangs must not keep the next one from being made. */
const ANSWER_MS = 120_000;
type Kept = {data: unknown; at: number; readAt: number; isBusy: boolean; isSettled: boolean; error?: string; listeners: Set<() => void>};
const kept = new Map<string, Kept>();

/** The last answer for `path`, or null until the first one lands. */
export function useAsked<T>(path: string, token: string, everyMs: number, isWanted = true): T | null {
  const key = `${token} ${path}`;
  let entry = kept.get(key);
  if (!entry) kept.set(key, (entry = {data: null, at: 0, readAt: 0, isBusy: false, isSettled: false, listeners: new Set()}));
  const mine = entry;
  const [, setSeen] = useState(0);
  useEffect(() => {
    if (!isWanted) return;
    const redraw = () => setSeen(n => n + 1);
    mine.listeners.add(redraw);
    const ask = async () => {
      if (mine.isBusy || Date.now() - mine.at < everyMs) return;
      mine.isBusy = true;
      mine.at = Date.now();
      try {
        const reply = await fetch(path, {headers: {Authorization: `Bearer ${token}`}, cache: 'no-store', signal: AbortSignal.timeout(ANSWER_MS)});
        if (!reply.ok) {
          mine.error = ((await reply.json().catch(() => ({}))) as {error?: string}).error;
          throw new Error();
        }
        const asked = mine.at;
        mine.data = await reply.json();
        mine.readAt = asked;
      } catch {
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
  }, [mine, path, token, everyMs, isWanted]);
  return mine.data as T | null;
}

/** Whether `path` has answered or failed once: `useAsked` gives null before, and for a failure. */
export const isSettled = (path: string, token: string): boolean => kept.get(`${token} ${path}`)?.isSettled ?? false;

/** When what `useAsked` holds was asked for. */
export const readAt = (path: string, token: string): number => kept.get(`${token} ${path}`)?.readAt ?? 0;

/** The hub's words for the last request of `path` it refused. */
export const askError = (path: string, token: string): string | undefined => kept.get(`${token} ${path}`)?.error;
