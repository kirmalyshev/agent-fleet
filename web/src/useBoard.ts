import {useEffect, useState} from 'react';
import type {Board} from './board.ts';

const POLL_MS = 3000;
const ANSWER_MS = 30_000;

/** `askedAt` is when the last answered poll began; `skew` is the hub's clock less this one's, for the deadlines it names. */
export type Live = {data: Board | null; path: string; loadedAt: number; askedAt: number; error: string | null; skew: number};
const NOTHING: Live = {data: null, path: '/board', loadedAt: 0, askedAt: 0, error: null, skew: 0};

/** The first `/board` request, which `index.html` sends before this script has loaded. */
type Early = {token: string; askedAt: number; answeredAt: number; reply: Promise<Response>};
declare global {
  interface Window {
    early?: Early;
  }
}

/** The early request, once, when it asked what this poll would ask. */
function takeEarly(token: string, path: string): Early | undefined {
  const early = window.early;
  delete window.early;
  return early && early.token === token && path === '/board' ? early : undefined;
}

/**
 * The hub's board, asked again 3 seconds after each answer. An unchanged board is a 304, or the
 * same text, and redraws nothing but its age. `onRefused` runs when the hub refuses the token.
 * `path` is `/board` or `/board?all=1`; one answer's text and ETag belong to one of them.
 */
export function useBoard(token: string, path: string, onRefused: () => void): Live {
  const [live, setLive] = useState(NOTHING);
  useEffect(() => {
    const stop = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    let etag: string | null = null;
    let body: string | null = null;
    const poll = async () => {
      try {
        const headers: Record<string, string> = {Authorization: `Bearer ${token}`};
        if (etag) headers['If-None-Match'] = etag;
        const signal = AbortSignal.any([stop.signal, AbortSignal.timeout(ANSWER_MS)]);
        const early = takeEarly(token, path);
        const askedAt = early?.askedAt ?? Date.now();
        const reply = await (early?.reply ?? fetch(path, {headers, cache: 'no-store', signal}));
        if (reply.status === 401) return onRefused();
        if (!reply.ok && reply.status !== 304) throw new Error(`The hub answered ${reply.status}.`);
        const text = reply.status === 304 ? body : await reply.text();
        const fresh = text !== null && text !== body ? (JSON.parse(text) as Board) : null;
        if (stop.signal.aborted) return;
        if (reply.status !== 304) [body, etag] = [text, reply.headers.get('ETag')];
        // The reply's own date, not the body's `now`: the hub caches a body for up to a minute.
        // An early answer may have waited for this script: its date is compared with when it came.
        const sent = Date.parse(reply.headers.get('Date') ?? '');
        const answeredAt = early?.answeredAt || Date.now();
        setLive(was => {
          const skew = Number.isNaN(sent) ? was.skew : sent - answeredAt;
          // The date has no fraction of a second: a small difference is none.
          return {data: fresh ?? was.data, path, loadedAt: answeredAt, askedAt, error: null, skew: Math.abs(skew) < 2000 ? 0 : skew};
        });
      } catch (error) {
        if (stop.signal.aborted) return;
        const said = error instanceof Error && error.message.startsWith('The hub') ? error.message : 'The hub is unreachable.';
        setLive(was => ({...was, error: said}));
      }
      timer = setTimeout(poll, POLL_MS);
    };
    void poll();
    return () => {
      stop.abort();
      clearTimeout(timer);
    };
  }, [token, path, onRefused]);
  return live;
}
