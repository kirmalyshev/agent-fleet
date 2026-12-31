// What an open pane remembers of its typing across its sockets (#2879): every input until the
// machine the pane is on has said its end (docs/PROTOCOL.md, "A page that gives its name").
// No DOM, no socket: each call returns what to say on the socket and which inputs ended.
import type {Heard, Input} from './panes.ts';

/** What was typed, and the name of the file it was, if it was one. */
export type Typed = {input: Input; name?: string};
/** How a composed message ended. `unconfirmed`: it may or may not have reached the pane. */
export type Outcome = {how: 'typed'} | {how: 'refused'; why: string; isBlocked: boolean} | {how: 'unconfirmed'};
export type Settle = (outcome: Outcome) => void;

/** An input is tried for this long from its press; the pane's machine has the same limit. */
export const HOLDS_MS = 60_000;
/** The most that is kept. More is refused at once, and what is kept stays. */
export const MOST = 1000;
export const MOST_TEXT = 100_000;

/**
 * `off`: this hub remembers nothing, and the page types as before. `away`: kept, with no socket to
 * type on. `naming`: the name is said and not answered. `open`: what is typed goes at once.
 * `shut`: as `away`, but something was given up or refused. What is typed after it is not kept, or
 * "delete it" would go without the "do not" before it. `full`: the same on an open socket, where too
 * much has no answer yet.
 * `stopped`: nothing is typed under this name again, and the next socket starts as `off`.
 */
export type Mode = 'off' | 'away' | 'naming' | 'open' | 'shut' | 'full' | 'stopped';
export const MODES: Record<Mode, Mode[]> = {
  off: ['away'],
  away: ['naming', 'shut', 'off', 'stopped'],
  naming: ['open', 'away', 'shut', 'off', 'stopped'],
  open: ['full', 'away', 'stopped'],
  // Out only once the page is named on a socket: not by a try that fails, nor by a new terminal.
  shut: ['open', 'off', 'stopped'],
  // Out once all has its end, or with its socket.
  full: ['open', 'shut', 'stopped'],
  stopped: ['off'],
};

/** By both clocks: one may be set, and the other may stand still while the machine sleeps. */
type Moment = {wall: number; run: number};
const now = (): Moment => ({wall: Date.now(), run: performance.now()});
const since = (then: Moment) => Math.max(0, Math.round(Math.max(Date.now() - then.wall, performance.now() - then.run)));

type Entry = Typed & {
  settle?: Settle;
  pressed: Moment;
  /** The press on the clock of the pane's machine: its newest beat then, and the ms since. */
  beat?: number;
  after: number;
  /** Kept back, or sent before. */
  kept: boolean;
  /** Typed with no live socket, or left from an earlier one. */
  isCut: boolean;
  /** Given as it is first sent, so that what never went leaves no hole. */
  n?: number;
  /** When it went on this socket. */
  sentAt?: number;
};

type End = {entry: Typed & {settle?: Settle}; outcome: Outcome};
/** `lost`: these are given up, and the page names them. `plain`: to be sent as a page with no name does. */
export type Step = {say: object[]; ends: End[]; lost: Typed[] | null; refusal?: Heard; plain: (Typed & {settle?: Settle; beat?: number})[]};

const waiting = new Set<object>();
const watchers = new Set<() => void>();
/** The panes that hold typing back: a reload of the page would lose it. */
export const keptTyping = {
  count: () => waiting.size,
  subscribe: (watch: () => void) => {
    watchers.add(watch);
    return () => void watchers.delete(watch);
  },
};

const newName = () => Array.from(crypto.getRandomValues(new Uint8Array(16)), b => b.toString(16).padStart(2, '0')).join('');
const sizeOf = (input: Input) => ('text' in input ? input.text.length : 0);

export type Memory = ReturnType<typeof paneMemory>;

export function paneMemory() {
  let mode: Mode = 'off';
  let name = newName();
  /** In the order they were typed; those with a number come first. */
  let queue: Entry[] = [];
  /** The newest number sent. */
  let sent = 0;
  /** Something up to this number ended other than typed. Nothing newer goes before `heard` is said. */
  let gap: {upTo: number; isSaid: boolean} | null = null;
  let beat: {at: number; came: Moment} | null = null;
  /** Of this socket. */
  let remembers = false;
  let isNamed = false;
  let namedAt = 0;
  let hasBeat = false;
  /** Refusals in a row on a socket whose name was known. */
  let refusals: number | null = null;
  const self = {};

  const move = (next: Mode) => {
    if (!MODES[mode].includes(next)) return false;
    mode = next;
    return true;
  };
  const isOn = () => mode === 'open' || mode === 'full';
  const isWaiting = () => queue.length > 0 && !isOn();
  /** By what it is not in, so that a new state is one of these until it says otherwise. */
  const isSaid = () => isNamed && !['off', 'away', 'stopped'].includes(mode);
  const step = (part: Partial<Step> = {}): Step => {
    const was = waiting.has(self);
    if (was !== isWaiting()) {
      if (was) waiting.delete(self);
      else waiting.add(self);
      watchers.forEach(tell => tell());
    }
    return {say: [], ends: [], lost: null, plain: [], ...part};
  };

  /** Gives `entries` up: a composed message says so in its field, the rest is named. */
  const unconfirmed = (entries: Entry[]) => ({
    ends: entries.filter(e => e.settle).map((entry): End => ({entry, outcome: {how: 'unconfirmed'}})),
    lost: entries.filter(e => !e.settle).map(({input, name}) => ({input, name})),
  });
  const giveUp = () => {
    const all = queue;
    queue = [];
    if (sent) gap = {upTo: sent, isSaid: false};
    return unconfirmed(all);
  };
  const isOld = () => queue.length > 0 && queue[0].sentAt === undefined && since(queue[0].pressed) >= HOLDS_MS;
  const renew = () => {
    name = newName();
    [sent, gap] = [0, null];
  };

  /** What may go now, in order. */
  const flow = (): object[] => {
    if (mode !== 'open') return [];
    const say: object[] = [];
    const go = (entry: Entry) => {
      if (entry.sentAt !== undefined) return;
      entry.n ??= ++sent;
      entry.sentAt = Date.now();
      say.push({...entry.input, beat: entry.beat, after: entry.after, ...(entry.kept && {kept: true}), n: entry.n});
    };
    if (gap && !gap.isSaid) {
      const {upTo} = gap;
      // What was typed before the gap has an end of its own first.
      const before = queue.filter(e => e.n !== undefined && e.n <= upTo);
      before.forEach(go);
      if (before.length) return say;
      say.push({type: 'heard', n: upTo});
      gap.isSaid = true;
    }
    queue.forEach(go);
    return say;
  };

  const introduce = (): object[] => {
    if (!remembers || !hasBeat || isNamed || !beat || !(mode === 'shut' || move('naming'))) return [];
    isNamed = true;
    namedAt = Date.now();
    const first = queue[0]?.n;
    return [{type: 'name', name, sent, ended: first === undefined ? sent : first - 1, beat: beat.at, after: since(beat.came)}];
  };

  /** This socket's hub types without names. */
  const forget = (): Step => {
    if (mode === 'off' || !move('off')) return step();
    const all = queue;
    queue = [];
    renew();
    // Typed on this very socket and never sent: it goes as ever. Else nobody knows what became of it.
    if (all.every(e => e.n === undefined && !e.isCut)) return step({plain: all});
    return step(unconfirmed(all));
  };

  return {
    mode: () => mode,
    /** What is typed is kept until it has its end, also with no socket. */
    isKeeping: () => mode !== 'off' && mode !== 'stopped',
    /** What is typed now is kept: nothing before it was given up. */
    isTaking: () => mode === 'away' || mode === 'naming' || mode === 'open',
    /** This page said its name on this socket, and types under it: a word that ends typing is for it. */
    isSaid,
    /** A composed message went on this socket and has no end yet: its answer is on the way. */
    isAnswerDue: () => isOn() && queue.some(e => e.settle),
    /** Something is kept back. */
    isWaiting,
    /** Until the oldest of what is kept back is given up. */
    left: () => (isWaiting() ? Math.max(0, HOLDS_MS - since(queue[0].pressed)) : null),
    /** Since when an answer is waited for on this socket. */
    askedAt: () => (isOn() ? (queue[0]?.sentAt ?? null) : isSaid() ? namedAt : null),
    hasMessage: () => queue.some(e => e.settle),

    remembers() {
      remembers = true;
      if (mode === 'off') move('away');
      return step({say: introduce()});
    },
    beat(at: number) {
      beat = {at, came: now()};
      hasBeat = true;
      for (const entry of queue) if (entry.beat === undefined) entry.beat = Math.max(0, at - since(entry.pressed));
      return step({say: introduce()});
    },
    /** The socket's first frame: by then its hub has said whether it remembers. */
    drawn: () => (remembers ? step() : forget()),
    named({on, known}: {on: boolean; known: boolean}) {
      if (mode !== 'naming' && !(mode === 'shut' && isNamed)) return step();
      if (!on) return forget();
      move('open');
      refusals = known ? 0 : null;
      // Sent to a program that is gone: each may have arrived, and what is behind it stays out.
      const ended = isOld() || (!known && queue[0]?.n !== undefined) ? giveUp() : {};
      return step({...ended, say: flow()});
    },
    /** `null`: it is refused, as too much is kept already or something before it did not go. */
    press(input: Input, name: string | undefined, settle: Settle | undefined, isLive: boolean): Step | null {
      if (mode === 'shut' || mode === 'full') return null;
      const isFull = mode !== 'open' && queue.reduce((sum, e) => sum + sizeOf(e.input), sizeOf(input)) > MOST_TEXT;
      if (queue.length >= MOST || isFull) {
        move(mode === 'open' ? 'full' : 'shut');
        return null;
      }
      queue.push({input, name, settle, pressed: now(), beat: beat?.at, after: beat ? since(beat.came) : 0, kept: mode !== 'open' || (!!gap && !gap.isSaid), isCut: !isLive});
      return step({say: flow()});
    },
    typed(n: number) {
      const done = queue.filter(e => e.n !== undefined && e.n <= n);
      queue = queue.filter(e => e.n === undefined || e.n > n);
      if (gap && n > gap.upTo) gap = null;
      if (refusals !== null && done.length) refusals = 0;
      if (mode === 'full' && !queue.length) move('open');
      return step({ends: done.map(entry => ({entry, outcome: {how: 'typed'}})), say: flow()});
    },
    /** `isStale`: the name was stopped while the page was away, so it needs a new one and a new socket. */
    refused(message: Extract<Heard, {type: 'refused'}> & {n: number}): Step & {isStale?: boolean} {
      const {from = message.n, n, why, blocked, fate} = message;
      const isHit = (e: Entry) => e.n !== undefined && e.n >= from && e.n <= n;
      const hit = queue.filter(isHit);
      // Said again, or about what this page gave up already.
      if (!hit.length) return step();
      const at = queue.indexOf(hit[0]);
      const behind = queue.slice(at + hit.length);
      queue = queue.slice(0, at);
      gap = {upTo: sent, isSaid: false};
      const isMaybe = fate === 'may_have_arrived';
      const outcome: Outcome = isMaybe ? {how: 'unconfirmed'} : {how: 'refused', why, isBlocked: !!blocked};
      const keys = hit.filter(e => !e.settle);
      const rest = unconfirmed(behind);
      const isNamedToo = isMaybe || behind.length > 0;
      if (refusals !== null && !blocked) refusals++;
      const isStale = refusals === 2;
      const done = {
        ends: [...hit.filter(e => e.settle).map((entry): End => ({entry, outcome})), ...rest.ends],
        lost: isNamedToo ? [...keys.map(({input, name}) => ({input, name})), ...rest.lost] : null,
        // Its words say "not typed", which nobody knows of what may have arrived.
        ...(keys.length > 0 && !isMaybe && {refusal: message}),
      };
      if (isStale) {
        const before = giveUp();
        done.ends.unshift(...before.ends);
        if (before.lost.length) done.lost = [...before.lost, ...(done.lost ?? [])];
        move('stopped');
        renew();
      }
      if (mode === 'full' && !queue.length) move('open');
      return {...step({...done, say: flow()}), isStale};
    },
    /** The program ends: all up to `n` is settled, and nothing after it was typed or will be. */
    last(n: number) {
      if (!isSaid()) return step();
      if (mode !== 'shut') move(mode === 'full' ? 'shut' : 'away');
      const done = queue.filter(e => e.n !== undefined && e.n <= n);
      queue = queue.filter(e => e.n === undefined || e.n > n);
      for (const entry of queue) [entry.n, entry.sentAt, entry.kept, entry.isCut] = [undefined, undefined, true, true];
      [sent, gap] = [n, null];
      return step({ends: done.map(entry => ({entry, outcome: {how: 'typed'}}))});
    },
    /** The socket is gone, or a new one begins: what has no end stays. */
    cut() {
      [remembers, isNamed, hasBeat, refusals] = [false, false, false, null];
      if (mode === 'stopped') move('off');
      else if (mode === 'full') move('shut');
      else if (mode === 'naming' || mode === 'open') move('away');
      for (const entry of queue) [entry.sentAt, entry.kept, entry.isCut] = [undefined, true, true];
      if (gap) gap.isSaid = false;
      return step();
    },
    /** What is kept back too long is given up, and all behind it. */
    expire() {
      if (!isWaiting() || !isOld()) return step();
      move('shut');
      return step(giveUp());
    },
    /** Something typed did not go and was named while there is no live socket. */
    shut: () => void (!isOn() && move('shut')),
    /** Nothing is typed any more: the pane ended, or typing there was turned off. */
    stop() {
      const all = giveUp();
      if (mode !== 'off') {
        move('stopped');
        renew();
      }
      return step(all);
    },
  };
}
