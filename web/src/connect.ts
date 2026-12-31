// Showing a phone the code that pairs it (#3175): the dialog's states and its one table. No DOM
// here. The code lives in this value alone: nothing stores it, logs it or puts it in the address.

/** Why there is no code. */
export type Why = {why: 'off'} | {why: 'older'} | {why: 'refused'; said: string};

/** `known` are the phones paired before this code: one that is not among them took it. */
export type Code = {link: string; qr: string[]; until: number; known: string[]};

/** `attempt` counts the presses that asked for a code: a late word of an older one is refused. */
export type Connect = {attempt: number} & (
  | {at: 'closed'}
  | {at: 'asking'}
  | ({at: 'shown'} & Code)
  | {at: 'over'}
  | {at: 'paired'; name: string}
  | ({at: 'failed'} & Why)
);

export type Move = {attempt: number} & (
  | {do: 'ask'}
  | ({do: 'show'} & Code)
  | ({do: 'fail'} & Why)
  | {do: 'expire'}
  | {do: 'pair'; name: string}
  | {do: 'close'}
);

export const CLOSED: Connect = {at: 'closed', attempt: 0};

/** The whole table: a move it does not list leaves the state as it is. */
export function next(state: Connect, move: Move): Connect {
  const {attempt} = move;
  if (move.do === 'close') return {at: 'closed', attempt: state.attempt};
  if (move.do === 'ask') {
    const isFree = state.at === 'closed' || state.at === 'over' || state.at === 'paired' || state.at === 'failed';
    return isFree && attempt > state.attempt ? {at: 'asking', attempt} : state;
  }
  if (attempt !== state.attempt) return state;
  if (move.do === 'show' && state.at === 'asking') {
    const {link, qr, until, known} = move;
    return {at: 'shown', attempt, link, qr, until, known};
  }
  if (move.do === 'fail' && state.at === 'asking') {
    return move.why === 'refused' ? {at: 'failed', attempt, why: 'refused', said: move.said} : {at: 'failed', attempt, why: move.why};
  }
  if (move.do === 'expire' && state.at === 'shown') return {at: 'over', attempt};
  if (move.do === 'pair' && (state.at === 'shown' || state.at === 'over')) return {at: 'paired', attempt, name: move.name};
  return state;
}

export type Device = {name: string; paired_at: string};
/** One pairing of one phone: a phone paired again under its name is another. */
export const pairing = (d: Device) => `${d.paired_at} ${d.name}`;

/** Whole minutes, the one begun counted: "1 minute left" to its last second. */
export const minutesLeft = (until: number, now: number) => Math.ceil((until - now) / 60_000);
