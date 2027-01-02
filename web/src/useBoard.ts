import {useEffect, useState} from 'react';
import type {Board} from './board.ts';
import {asksForChanges, distrust, isDelta, next} from './delta.ts';

const POLL_MS = 3000;
const ANSWER_MS = 30_000;
/** How long the page goes on with boards it put together itself before it compares one with the hub's (#3117). */
const CHECK_MS = 600_000;

/** `askedAt` is when the last answered poll began; `isHeld`, that the hub keeps the next one until there is news; `skew` is the hub's clock less this one's, for the deadlines it names. */
export type Live = {data: Board | null; path: string; loadedAt: number; askedAt: number; isHeld: boolean; error: string | null; skew: number;
  /** The name of the page the hub serves now; `null` from a hub that names none. */
  page: string | null};
const NOTHING: Live = {data: null, path: '/board', loadedAt: 0, askedAt: 0, isHeld: false, error: null, skew: 0, page: null};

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
  return early && early.token === token && path === '/board?ended=1d' ? early : undefined;
}

/** The least time between the answers of a hub that keeps requests. */
const GAP_MS = 1000;

const asks = new EventTarget();
/**
 * Something was pressed: a kept request is given up, so that the press has a connection, and the
 * board is asked anew, so that one asked after the hub's reply tells what came of it.
 */
export const askBoard = () => void asks.dispatchEvent(new Event('ask'));

/** Resolves once what React was told is on the screen. */
const painted = () => new Promise<void>(done => requestAnimationFrame(() => setTimeout(done)));
const isVisible = () => document.visibilityState === 'visible';

/**
 * The hub's board. A hub that keeps a request until the board is another one (`Board-Wait`) is
 * asked again 1 second after each answer, or 4 times what a new board took to arrive and draw;
 * any other hub, and a hidden page, 3 seconds after. An unchanged board is a 304, or the same
 * text, and redraws nothing but its age. `onRefused` runs when the hub refuses the token.
 * `path` is `/board`, `/board?ended=1d` or `/board?all=1`; one answer's text and ETag belong to one of them.
 * The hub answers with what changed since the board held here, where it can (`delta.ts`).
 */
export function useBoard(token: string, path: string, onRefused: () => void): Live {
  const [live, setLive] = useState(NOTHING);
  useEffect(() => {
    let turn = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    let etag: string | null = null;
    /** The last answer, when it was a whole board. */
    let body: string | null = null;
    /** The board as the hub has it. The page's own changes to it are made elsewhere, on a copy. */
    let held: Board | null = null;
    /** Changes were put into it since the hub last sent it whole. */
    let isMerged = false;
    /** When it was last the hub's own, or the page last asked for a check, whether that got through or not. */
    let checkedAt = 0;
    /** The seconds the hub keeps a request; 0: it keeps none. */
    let holds = 0;
    let isWaiting = false;
    const poll = async (mayWait: boolean) => {
      clearTimeout(timer);
      turn.abort();
      const mine = (turn = new AbortController());
      const isCheck = isMerged && performance.now() - checkedAt >= CHECK_MS;
      // Now and not once it is answered: on a line too slow for a whole board every poll would be one more check.
      if (isCheck) checkedAt = performance.now();
      const seconds = mayWait && !isCheck && etag && isVisible() ? holds : 0;
      isWaiting = seconds > 0;
      // The ages on the page go on while nothing arrives.
      const ticks = seconds ? setInterval(() => setLive(was => ({...was})), POLL_MS) : undefined;
      let gap = POLL_MS;
      try {
        const headers: Record<string, string> = {Authorization: `Bearer ${token}`};
        if (etag && !isCheck) headers['If-None-Match'] = etag;
        const signal = AbortSignal.any([mine.signal, AbortSignal.timeout(ANSWER_MS)]);
        const early = takeEarly(token, path);
        const askedAt = early?.askedAt ?? Date.now();
        const query = [seconds && `wait=${seconds}`, asksForChanges() && `since=${encodeURIComponent(etag ?? '')}`, isCheck && 'whole=1'].filter(Boolean).join('&');
        const url = query ? `${path}${path.includes('?') ? '&' : '?'}${query}` : path;
        const reply = await (early?.reply ?? fetch(url, {headers, cache: 'no-store', signal}));
        const heardAt = performance.now();
        if (reply.status === 401) return onRefused();
        if (!reply.ok && reply.status !== 304) throw new Error(`The hub answered ${reply.status}.`);
        const text = reply.status === 304 ? null : await reply.text();
        const answer = text !== null && text !== body ? (JSON.parse(text) as Board) : null;
        if (mine.signal.aborted) return;
        let fresh = answer;
        if (answer && isDelta(answer)) {
          const {board, wrong} = next(held, etag, answer);
          if (wrong.length) distrust(token, wrong);
          if (!board) {
            // The board shown is an older one of the hub's own. This request brings the whole.
            etag = body = null;
            return void poll(false);
          }
          [fresh, body] = [board, null];
          if (answer.whole) isMerged = false;
          else isMerged ||= board !== held;
        } else if (text !== null) [body, isMerged, checkedAt] = [text, false, performance.now()];
        if (text !== null) etag = reply.headers.get('ETag');
        held = fresh ?? held;
        holds = Number(reply.headers.get('Board-Wait')) || 0;
        const isHeld = holds > 0;
        const page = reply.headers.get('Board-Page');
        // The reply's own date, not the body's `now`: the hub caches a body for up to a minute.
        // An early answer may have waited for this script: its date is compared with when it came.
        const sent = Date.parse(reply.headers.get('Date') ?? '');
        const answeredAt = early?.answeredAt || Date.now();
        setLive(was => {
          const skew = Number.isNaN(sent) ? was.skew : sent - answeredAt;
          // The date has no fraction of a second: a small difference is none.
          return {data: fresh ?? was.data, path, loadedAt: answeredAt, askedAt, isHeld, error: null, skew: Math.abs(skew) < 2000 ? 0 : skew, page};
        });
        if (isHeld && isVisible()) {
          if (fresh) await painted();
          gap = Math.max(GAP_MS, fresh ? 4 * (performance.now() - heardAt) : 0);
        }
      } catch (error) {
        if (mine.signal.aborted) return;
        holds = 0;
        const said = error instanceof Error && error.message.startsWith('The hub') ? error.message : 'The hub is unreachable.';
        setLive(was => ({...was, isHeld: false, error: said}));
      } finally {
        clearInterval(ticks);
      }
      if (!mine.signal.aborted) timer = setTimeout(poll, gap, true);
    };
    const askNow = () => void poll(false);
    // A hidden page keeps no request: the browser has few connections to one hub.
    const seen = () => {
      if (isVisible()) {
        if (holds) askNow();
      } else if (isWaiting) {
        turn.abort();
        isWaiting = false;
        timer = setTimeout(poll, POLL_MS, false);
      }
    };
    asks.addEventListener('ask', askNow);
    document.addEventListener('visibilitychange', seen);
    void poll(false);
    return () => {
      asks.removeEventListener('ask', askNow);
      document.removeEventListener('visibilitychange', seen);
      turn.abort();
      clearTimeout(timer);
    };
  }, [token, path, onRefused]);
  return live;
}
