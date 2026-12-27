// The splits of Panes (#1465): the agents whose panes are on the screen, in order. The focused one is the
// agent the address names. No DOM here.

export const MOST = 3;

/**
 * The panes when the address goes from `from` to `to`: one already on the screen stays where it is,
 * another takes the place of the focused one. The address of a pane just closed is still `from`, and
 * brings nothing back.
 */
export function shows(panes: string[], from: string | null, to: string | null): string[] {
  if (!to || panes.includes(to)) return panes;
  if (!panes.length) return [to];
  if (to === from) return panes;
  const at = Math.max(0, panes.indexOf(from ?? ''));
  return panes.map((key, i) => (i === at ? to : key));
}

/** One more pane after `from`, with the first of `order` not on the screen; null without room or anyone. */
export function added(panes: string[], from: string, order: string[]): {panes: string[]; key: string} | null {
  const key = order.find(k => !panes.includes(k));
  if (panes.length >= MOST || key === undefined) return null;
  const at = panes.indexOf(from) + 1;
  return {panes: [...panes.slice(0, at), key, ...panes.slice(at)], key};
}

/** Without the pane of `key`, and who has the focus then; null for the last one, which stays. */
export function without(panes: string[], key: string): {panes: string[]; next: string} | null {
  const at = panes.indexOf(key);
  if (at < 0 || panes.length < 2) return null;
  const rest = panes.filter(k => k !== key);
  return {panes: rest, next: rest[Math.max(0, at - 1)]};
}

/** The pane before or after `from`, going round. */
export const beside = (panes: string[], from: string, step: 1 | -1) => panes[(panes.indexOf(from) + step + panes.length) % panes.length];
