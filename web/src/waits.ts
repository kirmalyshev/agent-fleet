// What a waiting task says (#3241): the hub works out for whom (`task_wait`), the page words it.

export type TaskWait = {
  kind: 'operator' | 'outside' | 'not-said' | 'inside';
  who?: string | null;
  what: string;
  since?: string;
  /** A blocker holds it, which a time can end. */
  timed: boolean;
  again?: string;
  /** Its owner agent does not work, or it has none. */
  idle: boolean;
};

/** A time of today by the clock, of another day with its date too. */
const at = (iso: string, now: number) => {
  const time = new Date(iso);
  const clock = time.toLocaleTimeString('en-GB', {hour: '2-digit', minute: '2-digit'});
  return time.toDateString() === new Date(now).toDateString() ? clock : `${time.toLocaleDateString('en-GB', {day: 'numeric', month: 'short'})} ${clock}`;
};

/** The same words as `agent-fleet task ls`, without what it waits with: that is the blocker's, shown beside it. */
export function waitWords(w: TaskWait, now = Date.now()): string {
  const first = {
    operator: 'waits for the operator',
    outside: `waits for ${w.who}, outside the fleet`,
    inside: `waits for ${w.who}, inside the fleet`,
    'not-said': 'waits (for whom is not said)',
  }[w.kind];
  const since = w.since ? `, since ${at(w.since, now)}` : '';
  const again = w.again ? `, looked at again ${at(w.again, now)}` : w.timed ? ', no time is set to look again' : '';
  return `${first}${since}${again}${w.idle && w.kind !== 'inside' ? '; no agent works on it' : ''}`;
}
