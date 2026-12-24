// The last board this browser drew, so the next open shows it at once (#1534). It is deleted on
// signing out and on a refused token, and drawn only by the very page that kept it.
import type {Board} from './board.ts';
import {TOKEN, load, save} from './storage.ts';

const KEY = 'agent-fleet-board';
/** The build puts a hash of the page here: a board of another shape is another page's. */
const PAGE = '__AF_PAGE_ID__';
/** Not under `npm run dev`, where the placeholder stays and the code changes under one name. */
const isBuilt = PAGE[0] !== '_';

export type Kept = {data: Board; at: number};

export function readKept(token: string): Kept | null {
  const stored = load(KEY);
  if (stored === null) return null;
  try {
    const cut = stored.indexOf('\n');
    const head = JSON.parse(stored.slice(0, cut)) as {page: string; token: string; at: number};
    if (isBuilt && head.page === PAGE && head.token === token) return {data: JSON.parse(stored.slice(cut + 1)) as Board, at: head.at};
  } catch {
    // Cut short or not ours: dropped like any other.
  }
  dropKept();
  return null;
}

/** `body` is the hub's answer as sent. Nothing is kept for a token that is signed out by now. */
export function keepBoard(token: string, body: string, at: number) {
  if (!isBuilt || load(TOKEN) !== token) return;
  // A board too big for the storage leaves none: an older one must not stay in its place.
  dropKept();
  save(KEY, `${JSON.stringify({page: PAGE, token, at})}\n${body}`);
}

export const dropKept = () => save(KEY, null);
