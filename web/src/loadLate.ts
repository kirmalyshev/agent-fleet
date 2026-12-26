// Gets the late part of the page from the hub (#2090, #2166) and runs it as an inline script, the only kind
// the page's policy allows. Its first line says which build it is: a hub updated, or rolled back,
// under an open page gives another, and the page loads again to match it. Never over a person's
// words or a file on its way: then it says so and they load it again.
import {useEffect, useSyncExternalStore} from 'react';
import {answers, cards} from './inboxStore.ts';
import {uploads} from './upload.ts';

export type Late = typeof import('./late.ts');

/** The first line of the file this page was built with. */
declare const __LATE_MARK__: string;

/** The mark a reload was made for, so that one page does not reload over and over. */
const RELOADED = 'agent-fleet-late-reload';
const AGAIN_MS = 3000;

export type State = {late: Late | null; error: 'failed' | 'other-build' | null};
let state: State = {late: null, error: null};
const heard = new Set<() => void>();
const set = (next: State) => {
  state = next;
  heard.forEach(listener => listener());
};

/** Whether a reload now would lose something: typed text in a field, or a file, an answer or a message on its way. */
const isBusy = () =>
  uploads.count() > 0 ||
  Object.values(answers.get()).some(a => a.phase === 'saving' || a.phase === 'withdrawing') ||
  Object.values(cards()).some(card => card.send?.at === 'sending') ||
  Array.from(document.querySelectorAll<HTMLInputElement | HTMLTextAreaElement>('textarea, input:not([type="checkbox"]):not([type="radio"])')).some(field => field.value.trim() !== '');

function reloadOnce() {
  if (isBusy()) return;
  try {
    if (sessionStorage.getItem(RELOADED) === __LATE_MARK__) return;
    sessionStorage.setItem(RELOADED, __LATE_MARK__);
  } catch {
    // Without storage a reload could repeat for ever: the page says to reload instead.
    return;
  }
  location.reload();
}

async function fetched(): Promise<Late> {
  // The dev server builds it as any module.
  if (import.meta.env.DEV) return import('./late.ts');
  // Asked by index.html already, for an address that names a late tab: used once.
  const page = window as {earlyLate?: Promise<Response>; agentFleetLate?: Late};
  const early = page.earlyLate;
  delete page.earlyLate;
  // Low: a poll of the board and an answer on its way go first.
  const reply = await (early ?? fetch('/board/late.js', {signal: AbortSignal.timeout(30000), priority: 'low'}));
  // Not found is a hub from before this file; any other failure may pass.
  if (!reply.ok && reply.status !== 404) throw new Error(`the hub answered ${reply.status}`);
  const text = reply.ok ? await reply.text() : '';
  if (!text.startsWith(__LATE_MARK__)) {
    reloadOnce();
    set({late: null, error: 'other-build'});
    throw new Error('the hub serves another build');
  }
  const script = document.createElement('script');
  script.textContent = text;
  document.head.append(script);
  script.remove();
  const late = page.agentFleetLate;
  if (!late) throw new Error('the late part did not run');
  try {
    sessionStorage.removeItem(RELOADED);
  } catch {
    // No storage: nothing was kept.
  }
  return late;
}

let loading: Promise<void> | null = null;

/** One request at a time; a failed one is forgotten, so the next call asks again. */
export function loadLate(): void {
  if (state.late) return;
  loading ??= fetched().then(
    late => set({late, error: null}),
    () => {
      loading = null;
      if (state.error !== 'other-build') set({late: null, error: 'failed'});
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
