// What a waiting task says (#3241): the hub works out for whom (`task_wait`), the page words it.
import {taskState, type Task} from './board.ts';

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
  /** The hub's word that a task in work reads `waits`: an open question alone does not make it. */
  holds: boolean;
};

/**
 * What a task reads, the same on the Tasks tab and on its own page: one in work that is held reads
 * `waits`; what is stored stays `working`.
 */
export function taskReads(id: string, task: Task, waits?: Record<string, TaskWait>): {state: string; wait?: TaskWait} {
  const wait = waits?.[id];
  const stored = taskState(task) ?? '';
  return {state: wait?.holds && stored === 'working' ? 'waits' : stored, wait};
}

/** A time of today by the clock, of another day with its date too. */
const at = (iso: string, now: number) => {
  const time = new Date(iso);
  const clock = time.toLocaleTimeString('en-GB', {hour: '2-digit', minute: '2-digit'});
  return time.toDateString() === new Date(now).toDateString() ? clock : `${time.toLocaleDateString('en-GB', {day: 'numeric', month: 'short'})} ${clock}`;
};

/** As `task ls` says it, but the operator reads the board, so a wait for them is a wait for "you". */
export function waitWords(w: TaskWait, now = Date.now()): string {
  const first = {
    operator: 'Waits for you',
    outside: `Waits for ${w.who}, outside the fleet`,
    inside: `Waits for ${w.who}`,
    'not-said': 'Waits, for whom is not said',
  }[w.kind];
  const isOutside = w.kind === 'outside';
  return [
    first,
    w.since && `since ${at(w.since, now)}`,
    w.again ? `next look ${at(w.again, now)}` : isOutside && w.timed && 'no next look set',
    isOutside && w.idle && 'no agent works on it',
  ].filter(Boolean).join(' · ');
}
