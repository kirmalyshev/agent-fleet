// The tabs that are not the first drawing's (#2090): one module, asked for once the board is drawn.
// The hub serves a build's files under its hash, so after an update an open page's are gone: it then
// says so and offers to reload, and keeps what it has drawn.
import {useEffect, useSyncExternalStore} from 'react';

export type Late = typeof import('./late.ts');

const AGAIN_MS = 3000;

export type State = {late: Late | null; error: 'failed' | 'other-build' | null};
let state: State = {late: null, error: null};
const heard = new Set<() => void>();
const set = (next: State) => {
  state = next;
  heard.forEach(listener => listener());
};

/** Whether the hub still has this build's files. */
const isGone = () => fetch(import.meta.url, {method: 'HEAD', cache: 'no-store'}).then(reply => reply.status === 404, () => false);

/** What Astryx loads when first needed: taken early, so that an update later takes nothing away. */
const astryxLazy = () => (import.meta.env.DEV ? Promise.resolve() : import(/* @vite-ignore */ new URL('./lazy.js', import.meta.url).href));

let loading: Promise<void> | null = null;

/** One request at a time; a failed one is forgotten, so the next call asks again. */
export function loadLate(): void {
  if (state.late) return;
  loading ??= Promise.all([import('./late.ts'), astryxLazy()]).then(
    ([late]) => set({late, error: null}),
    async () => {
      loading = null;
      set({late: null, error: (await isGone()) ? 'other-build' : 'failed'});
    },
  );
}

const subscribe = (listener: () => void) => {
  heard.add(listener);
  return () => void heard.delete(listener);
};

/** The late part, asked for while `isWanted`, and again after a failure. */
export function useLate(isWanted: boolean): State {
  const now = useSyncExternalStore(subscribe, () => state);
  useEffect(() => {
    // Said once that this page is another build's, it asks no more: the person reloads.
    if (!isWanted || now.late || now.error === 'other-build') return;
    loadLate();
    const again = setInterval(loadLate, AGAIN_MS);
    return () => clearInterval(again);
  }, [isWanted, now.late, now.error]);
  return now;
}
