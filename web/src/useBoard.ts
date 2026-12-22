import {useEffect, useState} from 'react';
import type {Board} from './board.ts';

const POLL_MS = 3000;
const ANSWER_MS = 30_000;

export type Live = {data: Board | null; loadedAt: number; error: string | null};
const NOTHING: Live = {data: null, loadedAt: 0, error: null};

/**
 * The hub's board, asked again 3 seconds after each answer. An unchanged board is a 304, or the
 * same text, and redraws nothing but its age. `onRefused` runs when the hub refuses the token.
 */
export function useBoard(token: string, onRefused: () => void): Live {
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
        const reply = await fetch('/board', {headers, cache: 'no-store', signal});
        if (reply.status === 401) return onRefused();
        if (!reply.ok && reply.status !== 304) throw new Error(`The hub answered ${reply.status}.`);
        const text = reply.status === 304 ? body : await reply.text();
        const fresh = text !== null && text !== body ? (JSON.parse(text) as Board) : null;
        if (stop.signal.aborted) return;
        if (reply.status !== 304) [body, etag] = [text, reply.headers.get('ETag')];
        setLive(was => ({data: fresh ?? was.data, loadedAt: Date.now(), error: null}));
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
  }, [token, onRefused]);
  return live;
}
