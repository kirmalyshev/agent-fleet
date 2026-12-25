// Gets the terminal's code from the hub (#1767) and runs it as an inline script, the only kind the
// page's policy allows. Its first line says which build it is: a hub updated, or rolled back, under
// an open page gives another, and the page loads again to match it.

export type TermCode = typeof import('./term.ts');

/** The first line of the code this page was built with. */
declare const __TERM_MARK__: string;

/** The mark a reload was made for, so that one page does not reload over and over. */
const RELOADED = 'agent-fleet-term-reload';

export let loaded: TermCode | null = null;
let loading: Promise<TermCode> | null = null;

function reloadOnce() {
  try {
    if (sessionStorage.getItem(RELOADED) === __TERM_MARK__) return;
    sessionStorage.setItem(RELOADED, __TERM_MARK__);
  } catch {
    // Without storage a reload could repeat for ever: the pane says to reload instead.
    return;
  }
  location.reload();
}

async function fetched(): Promise<TermCode> {
  // The dev server builds it as any module.
  if (import.meta.env.DEV) return import('./term.ts');
  const reply = await fetch('/board/term.js', {signal: AbortSignal.timeout(30000)});
  // Not found is a hub from before this file; any other failure may pass.
  if (!reply.ok && reply.status !== 404) throw new Error(`the hub answered ${reply.status}`);
  const text = reply.ok ? await reply.text() : '';
  if (!text.startsWith(__TERM_MARK__)) {
    reloadOnce();
    throw new Error('the hub has another terminal code');
  }
  const script = document.createElement('script');
  script.textContent = text;
  document.head.append(script);
  script.remove();
  const code = (window as {agentFleetTerm?: TermCode}).agentFleetTerm;
  if (!code) throw new Error('the terminal code did not run');
  try {
    sessionStorage.removeItem(RELOADED);
  } catch {
    // No storage: nothing was kept.
  }
  return code;
}

/** One request at a time; a failed one is forgotten, so the next call asks again. */
export function loadTerm(): Promise<TermCode> {
  loading ??= fetched().then(
    code => (loaded = code),
    error => {
      loading = null;
      throw error;
    },
  );
  return loading;
}
