// The Panes tab's logic (#1397): who is shown where, what a key sends, and one socket's state.
import type {Command} from './command.ts';

export type Seat = {
  agent: string;
  role: 'root-coordinator' | 'domain-lead';
  domain: string | null;
  host: string;
  /** The incarnation: it changes when the agent is replaced under the same name. */
  life: string;
  state: string;
  /** Why there is no terminal for it, if there is none. */
  reason: string | null;
  /** What a person runs about it, in order: for an agent of another machine. */
  commands?: (Command & {says?: string})[];
  /** What turning those commands on exposes, said after them. */
  price?: string;
  /** It runs on another computer than the hub: its terminal is read only (#2500). */
  remote?: boolean;
};

/** One entry of the picker: the coordinator's, or one lead's. It outlives who fills it. */
export type Slot = {key: string; seat: Seat; isGone: boolean; replaced: string | null};

/** The coordinator by its place, so a new holder takes it over; a lead by its own id: two can own one domain. */
const keyOf = (seat: Seat) => (seat.role === 'root-coordinator' ? 'coordinator' : seat.agent);

/** Where Panes shows `agent`, or `null`: it has no seat there, or a seat with no terminal. */
export function paneAddress(roster: Seat[], agent: string): string | null {
  const seat = roster.find(s => s.agent === agent && !s.reason);
  return seat ? `#panes/${encodeURIComponent(keyOf(seat))}` : null;
}

/** The roster over what was shown: a seat that left stays, marked, and a new occupant is named. */
export function fill(before: Slot[], roster: Seat[]): Slot[] {
  const next = new Map(roster.map(seat => [keyOf(seat), seat]));
  const kept = before.map(slot => {
    const seat = next.get(slot.key);
    next.delete(slot.key);
    if (!seat) return {...slot, isGone: true};
    const isNew = seat.agent !== slot.seat.agent || seat.life !== slot.seat.life;
    return {key: slot.key, seat, isGone: false, replaced: isNew ? slot.seat.agent : slot.replaced};
  });
  const added = [...next].map(([key, seat]) => ({key, seat, isGone: false, replaced: null}));
  // The coordinator is first, wherever it was first seen.
  return [...kept, ...added].sort((a, b) => Number(b.key === 'coordinator') - Number(a.key === 'coordinator'));
}

/** The slot shown: the first where none is asked for; else the one with that key, or with that bare
 *  name where one alone has it. Two or none: nobody, so that nothing typed reaches another agent. */
export function shownOf(slots: Slot[], asked: string | null): Slot | undefined {
  if (asked === null) return slots[0];
  const named = slots.filter(s => shortName(s.seat.agent) === asked);
  return slots.find(s => s.key === asked) ?? (named.length === 1 ? named[0] : undefined);
}

export const shortName = (agent: string) => agent.slice(agent.lastIndexOf('/') + 1);

/** A lead is called by its own name: most have no domain, and two can have one. */
export const heading = ({key, seat}: Slot) => (key === 'coordinator' ? 'Coordinator' : shortName(seat.agent));

export const stateOf = ({seat, isGone}: Slot) => (isGone ? 'gone' : seat.reason ? 'no terminal' : seat.state);

export type Input = {type: 'text'; text: string} | {type: 'paste'; text: string} | {type: 'key'; key: 'up' | 'down' | 'left' | 'right'} | {type: 'history'; lines?: number} | {type: 'fit'; cols: number; rows: number} | {type: 'release'} | {type: 'file'; file: string} | {type: 'send'; text: string; files: string[]; anyway?: boolean};

const ARROWS = {A: 'up', B: 'down', C: 'right', D: 'left'} as const;

/**
 * The private modes by which a program asks for mouse or focus reports. The view has no mouse, and a
 * report would be typed into the pane.
 */
const REPORTING = new Set([9, 1000, 1002, 1003, 1004, 1005, 1006, 1015, 1016]);
export const onlyReports = (params: (number | number[])[]) => params.length > 0 && params.every(p => typeof p === 'number' && REPORTING.has(p));

/**
 * What xterm says was typed. An arrow goes by name: the frames need not say which cursor-key
 * mode the program in the pane is in, and the hub’s machine knows it.
 */
export function typed(data: string): Input {
  const arrow = /^\x1b[[O]([ABCD])$/.exec(data);
  return arrow ? {type: 'key', key: ARROWS[arrow[1] as keyof typeof ARROWS]} : {type: 'text', text: data};
}

/** The keys a phone keyboard lacks, each sent as xterm says the key typed. */
export const PHONE_KEYS: [name: string, input: Input][] = [
  ['Esc', typed('\x1b')],
  ['Ctrl+C', typed('\x03')],
  ['Tab', typed('\t')],
  ['Up', typed('\x1b[A')],
  ['Down', typed('\x1b[B')],
  ['Left', typed('\x1b[D')],
  ['Right', typed('\x1b[C')],
];

/** A terminal sends a pasted line break as Enter's byte; the pane brackets the whole when asked to. */
export const pasted = (text: string): Input => ({type: 'paste', text: text.replace(/\r\n|\n/g, '\r')});

/** Stands in Android's field, so that a Backspace in an empty one still changes it. */
export const FIELD_MARK = '\u200b';

/** What to type after the field went from `before` to `after`: a DEL for each character gone from its end, then the new ones. */
export function edited(before: string, after: string): string {
  // The cursor was put before the mark: what was typed there is new, and nothing is gone.
  if (before === FIELD_MARK && after.includes(FIELD_MARK)) return after.replaceAll(FIELD_MARK, '');
  const was = [...before];
  const is = [...after];
  let same = 0;
  while (same < was.length && same < is.length && was[same] === is[same]) same++;
  return '\x7f'.repeat(was.length - same) + is.slice(same).join('').replaceAll(FIELD_MARK, '');
}

/** The token beside the subprotocol, in hex: a WebSocket takes no header, and no URL holds it. */
export const protocols = (token: string) => [
  'agent-fleet.pane',
  `token.${Array.from(new TextEncoder().encode(token), b => b.toString(16).padStart(2, '0')).join('')}`,
];

/** `life`: a hub ends the socket of a page that was opened for another one than is there now. */
export const paneUrl = (page: {protocol: string; host: string}, agent: string, life: string) =>
  `${page.protocol === 'https:' ? 'wss' : 'ws'}://${page.host}/board/pane?agent=${encodeURIComponent(agent)}&life=${encodeURIComponent(life)}`;

/** One socket's state. */
export type Link = {state: 'connecting'} | {state: 'live'} | {state: 'gone'; why: string; isFinal?: boolean} | {state: 'lost'};

export type Heard = {type: 'frame'; bytes: Uint8Array; cols: number; rows: number} | {type: 'history'; text: string; noneAbove: boolean} | {type: 'refused'; why: string; n?: number; blocked?: boolean; from?: number; fate?: string} | {type: 'answers'} | {type: 'composes'} | {type: 'probed'; n: number} | {type: 'typed'; n: number} | {type: 'gone'; why: string; isFinal?: boolean} | {type: 'machine'; why: string; isTyping: boolean} | {type: 'fit'; on: boolean} | {type: 'reads'} | {type: 'scrolled'; isBack: boolean} | {type: 'newline'; text: string}
  /** Another computer's clock, each second, on a view that types there: a key says the newest it had. */
  | {type: 'beat'; at: number}
  /** Of a page that gives its name (#2879). */
  | {type: 'remembers'} | {type: 'named'; on: boolean; known: boolean} | {type: 'last'; n: number};

/** One message from the hub: a terminal frame, or the hub's word. */
export function heard(text: string): Heard | null {
  const m = JSON.parse(text);
  if (m.type === 'terminal.frame') return {type: 'frame', bytes: Uint8Array.from(atob(m.bytes), c => c.charCodeAt(0)), cols: m.width, rows: m.height};
  if (m.type === 'reads' || m.type === 'answers' || m.type === 'composes' || m.type === 'remembers') return {type: m.type};
  if (m.type === 'named') return {type: m.type, on: m.on === true, known: m.known === true};
  if (m.type === 'probed' || m.type === 'typed' || m.type === 'last') return {type: m.type, n: m.n};
  if (m.type === 'newline') return {type: m.type, text: m.text};
  if (m.type === 'fit') return {type: 'fit', on: m.on};
  if (m.type === 'history') return {type: 'history', text: m.text ?? '', noneAbove: m.none_above === true};
  if (m.type === 'beat') return typeof m.at === 'number' ? {type: m.type, at: m.at} : null;
  if (m.type === 'refused') return {type: m.type, why: m.reason, ...(m.n !== undefined && {n: m.n}), ...(m.blocked && {blocked: true}), ...(m.from !== undefined && {from: m.from}), ...(m.fate !== undefined && {fate: m.fate})};
  if (m.type === 'scrolled') return {type: m.type, isBack: m.back === true};
  if (m.type === 'gone') return {type: m.type, why: m.reason, ...(m.final && {isFinal: true})};
  // About a pane of another computer: why nothing is typed there, and then, once it says so, that
  // typing goes there.
  if (m.type === 'machine') return {type: m.type, why: m.why ?? '', isTyping: m.typing === true};
  return null;
}

/** A closed socket: the reason the hub gave stands, else the connection was lost. */
export const closed = (link: Link): Link => (link.state === 'gone' ? link : {state: 'lost'});

/** A cell's width and height, per pixel of font size. */
const CELL = {width: 0.61, height: 1.2};
const READABLE = 12;

/** The font size at which `cols` × `rows` fit the box; below the smallest the box scrolls. */
export function fontFor(box: {width: number; height: number}, cols: number, rows: number) {
  const fits = Math.min(box.width / (cols * CELL.width), box.height / (rows * CELL.height));
  return Math.max(READABLE, Math.min(15, Math.floor(fits * 2) / 2));
}

/** The pane size that fills the box at a readable font. */
export const sizeFor = (box: {width: number; height: number}) => ({
  cols: Math.floor(box.width / (READABLE * CELL.width)),
  rows: Math.floor(box.height / (READABLE * CELL.height)),
});
