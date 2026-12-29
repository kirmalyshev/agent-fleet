// One press on a goal (#2130), from the button to the hub's word. No DOM, no React.
// `idle → sending → done`, or `→ failed → sending` again. While it is sending, and once it is
// done, another press does nothing. A retry of the same words has the same id, so a hub that
// did take the first one takes it once.
import type {GoalDone, GoalPress, GoalRefusal, Words} from './goals.ts';

export type PressBody = GoalPress extends infer P ? (P extends unknown ? Omit<P, 'press'> : never) : never;

export type Pressing =
  | {at: 'idle'}
  | {at: 'sending'; press: string; body: PressBody}
  | {at: 'failed'; press: string; body: PressBody; error: string; /** The words as they are now. */ newest?: Words}
  | {at: 'done'; said?: 'coordinator'; told?: string[]};

export type Answered =
  | {ok: true; said?: 'coordinator'; held?: string; until?: string; strike?: string; told?: string[]; goal?: string; text?: string; already?: boolean}
  /** `conflict`: the hub says no, as things stand now. */
  | {ok: false; error: string; newest?: Words; conflict?: boolean};

/** `null`: this press is not taken. */
export function pressed(was: Pressing, body: PressBody, id: () => string): Extract<Pressing, {at: 'sending'}> | null {
  if (was.at === 'sending' || was.at === 'done') return null;
  const isRetry = was.at === 'failed' && JSON.stringify(was.body) === JSON.stringify(body);
  return {at: 'sending', press: isRetry ? was.press : id(), body};
}

/** A word on another press than the one on its way changes nothing. */
export function answered(was: Pressing, press: string, reply: Answered): Pressing {
  if (was.at !== 'sending' || was.press !== press) return was;
  if (reply.ok) return {at: 'done', said: reply.said, ...(reply.told && {told: reply.told})};
  return {at: 'failed', press, body: was.body, error: reply.error, newest: reply.newest};
}

const PRESS_MS = 30_000;

export async function postPress(token: string, body: GoalPress): Promise<Answered> {
  let reply: Response;
  try {
    reply = await fetch('/board/goals', {
      method: 'POST',
      headers: {Authorization: `Bearer ${token}`, 'Content-Type': 'application/json'},
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(PRESS_MS),
    });
  } catch {
    return {ok: false, error: 'The hub did not answer.'};
  }
  const said = (await reply.json().catch(() => null)) as (Partial<GoalDone> & Partial<GoalRefusal>) | null;
  if (reply.ok) return {ok: true, said: said?.said, held: said?.held, until: said?.until, strike: said?.strike, told: said?.told, goal: said?.goal, text: said?.text, already: said?.already};
  return {ok: false, error: said?.error ?? `The hub did not save it (${reply.status}).`, newest: said?.newest, conflict: reply.status === 409};
}
