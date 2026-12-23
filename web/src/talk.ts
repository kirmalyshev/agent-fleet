// The Talk tab's logic (#1465): the rows of its list, what is unread, and its keys. No DOM here.
import type {Item} from './inbox.ts';
import {heading, stateOf, type Slot} from './panes.ts';

/** What a row's mark says: needs you, working, done and not yet looked at, done, idle, nothing known. */
export type TalkState = 'asking' | 'working' | 'done' | 'read' | 'idle' | 'none';

/** What this browser last saw of an agent: its signature, since when, and whether it was shown. */
export type Seen = {sig: string; at: number | null; isSeen: boolean};

export type Row = {key: string; slot: Slot; name: string; state: TalkState; word: string; ask: Item | null; isUnread: boolean; second: string; since: number | null};

/** The open question this seat asked, the one that blocks work before the oldest. */
const askOf = (slot: Slot, open: Item[]) =>
  open
    .filter(item => item.ask.by === slot.seat.agent)
    .sort((a, b) => Number(b.blocks === true) - Number(a.blocks === true) || Date.parse(a.ask.since) - Date.parse(b.ask.since))[0] ?? null;

const signature = (slot: Slot, ask: Item | null) => `${slot.seat.life} ${stateOf(slot)} ${ask?.id ?? ''}`;

/**
 * What was seen, brought up to now. An agent met for the first time counts as looked at, with no
 * time: this browser did not see it change. One that changed is unread unless it is shown.
 */
export function note(before: Record<string, Seen>, slots: Slot[], open: Item[], shown: string | null, now: number): Record<string, Seen> {
  return Object.fromEntries(
    slots.map(slot => {
      const sig = signature(slot, askOf(slot, open));
      const was = before[slot.key];
      const is: Seen = !was ? {sig, at: null, isSeen: true} : was.sig === sig ? was : {sig, at: now, isSeen: false};
      return [slot.key, slot.key === shown && !is.isSeen ? {...is, isSeen: true} : is];
    }),
  );
}

export function rowOf(slot: Slot, open: Item[], seen: Record<string, Seen>): Row {
  const ask = askOf(slot, open);
  const word = stateOf(slot);
  const mine = seen[slot.key];
  const isUnread = mine ? !mine.isSeen : false;
  const state: TalkState =
    slot.isGone || slot.seat.reason ? (ask ? 'asking' : 'none') : ask || word === 'blocked' ? 'asking' : word === 'working' ? 'working' : word === 'done' ? (isUnread ? 'done' : 'read') : word === 'idle' ? 'idle' : 'none';
  const second = ask ? ask.ask.question : slot.seat.reason ? slot.seat.reason : [slot.seat.domain, slot.seat.host].filter(Boolean).join(' · ');
  return {key: slot.key, slot, name: heading(slot), state, word, ask, isUnread, second, since: mine?.at ?? null};
}

const rank = (row: Row) => (row.key === 'coordinator' ? 0 : row.state === 'asking' ? 1 : row.state === 'done' ? 2 : row.state === 'working' ? 3 : 4);

/**
 * The coordinator, then who needs you, unread done, working, the rest. While the pointer or the
 * focus is in the list, `held` is the order it had then: a row does not move under a press.
 */
export function ordered(rows: Row[], held: string[] | null): Row[] {
  const sorted = [...rows].sort((a, b) => rank(a) - rank(b) || a.name.localeCompare(b.name));
  if (!held) return sorted;
  const at = (row: Row) => {
    const found = held.indexOf(row.key);
    return found < 0 ? held.length : found;
  };
  return sorted.sort((a, b) => at(a) - at(b));
}

/** The next row after `from` that waits for the person, going round. */
export function nextWaiting(rows: Row[], from: string | null): string | null {
  const at = rows.findIndex(row => row.key === from);
  const round = [...rows.slice(at + 1), ...rows.slice(0, at + 1)];
  return round.find(row => row.state === 'asking' && row.key !== from)?.key ?? null;
}

export type TalkKey = {do: 'row'; n: number} | {do: 'next'} | {do: 'back'} | {do: 'jump'} | {do: 'terminal'} | {do: 'help'};

type Press = {code: string; altKey: boolean; ctrlKey: boolean; metaKey: boolean; shiftKey: boolean};

/** The list the help shows. `Mod` is ⌘ on a Mac, Ctrl elsewhere. */
export const TALK_KEYS: [keys: string, does: string][] = [
  ['Alt+1…9', 'Agent by row'],
  ['Alt+J', 'Next agent that waits for you'],
  ['Alt+Backquote', 'Back to the previous agent'],
  ['Mod+K', 'Jump to an agent by name'],
  ['Alt+T', 'Focus the terminal'],
  ['Alt+/', 'Show these keys'],
];

/** The chords the board takes; every other one reaches the pane. Read by the physical key. */
export function talkKey(press: Press, isMac: boolean): TalkKey | null {
  const {code, altKey, ctrlKey, metaKey, shiftKey} = press;
  if (shiftKey) return null;
  if (code === 'KeyK' && !altKey && (isMac ? metaKey && !ctrlKey : ctrlKey && !metaKey)) return {do: 'jump'};
  // AltGr is Ctrl+Alt on Windows: it types characters.
  if (!altKey || ctrlKey || metaKey) return null;
  const digit = /^Digit([1-9])$/.exec(code);
  if (digit) return {do: 'row', n: Number(digit[1])};
  if (code === 'KeyJ') return {do: 'next'};
  if (code === 'Backquote') return {do: 'back'};
  if (code === 'KeyT') return {do: 'terminal'};
  if (code === 'Slash') return {do: 'help'};
  return null;
}
