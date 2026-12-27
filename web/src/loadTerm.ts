// The terminal's code (#1767), a module of its own the page asks for when a pane is first shown. A
// hub updated under an open page no longer has the file: the pane then says to reload.

export type TermCode = typeof import('./term.ts');

export let loaded: TermCode | null = null;
let loading: Promise<TermCode> | null = null;

/** One request at a time; a failed one is forgotten, so the next call asks again. */
export function loadTerm(): Promise<TermCode> {
  loading ??= import('./term.ts').then(
    code => (loaded = code),
    error => {
      loading = null;
      throw error;
    },
  );
  return loading;
}
