// A press on its way into the hub, and an Undo on its way back (#1269). The hub holds the
// answer and sends it at its deadline; nothing here decides when.
import type {Item, Pending} from './inbox.ts';

/** `press` is made once per press and sent again on a retry, so the hub takes it once. */
/** `avoidable`: true on a card sent back, else left out (#2881). */
export type Press = {ask: string; press: string; answer: string; approve: boolean; replaces?: string; avoidable?: boolean};

/** `crypto.randomUUID` needs https; a hub is often plain http. */
export const pressId = () => Array.from(crypto.getRandomValues(new Uint8Array(16)), b => b.toString(16).padStart(2, '0')).join('');
/** What the hub said to a press. */
export type Reply =
  | {kind: 'held'; held: string; until: string}
  /** A hub without holding sends at once. */
  | {kind: 'sent'}
  /** Another device's answer is pending: the first wins. */
  | {kind: 'other'; pending: Omit<Pending, 'approve'> & {approve?: boolean}};
/** What the hub said to an Undo. */
export type Undone = {kind: 'undone'} | {kind: 'late'; answer?: string};

export type Phase = 'saving' | 'saved' | 'sent' | 'failed' | 'withdrawing' | 'withdrawn' | 'late';
export type Answer = Press & {phase: Phase; attempt: number; held?: string; until?: string; error?: string; isOthers?: boolean;
  /** The hub refused the press itself: sending the same one again cannot succeed. */
  final?: boolean;
  /** When the hub last answered about it: a board asked for later than this has seen it. */
  heardAt?: number};

export type Move = 'press' | 'held' | 'sent' | 'fail' | 'undo' | 'undone' | 'late' | 'keep' | 'seen' | 'discard';
/** The whole lifecycle. A move not listed here is refused. `null` is nothing in flight. */
export const MOVES: Record<Move, {from: (Phase | null)[]; to: Phase | null}> = {
  press: {from: [null, 'failed', 'sent', 'withdrawn', 'late'], to: 'saving'},
  held: {from: ['saving'], to: 'saved'},
  sent: {from: ['saving'], to: 'sent'},
  fail: {from: ['saving'], to: 'failed'},
  // `null`: after a reload the pending answer is the board's alone.
  undo: {from: [null, 'saved'], to: 'withdrawing'},
  undone: {from: ['withdrawing'], to: 'withdrawn'},
  late: {from: ['withdrawing'], to: 'late'},
  /** The Undo did not reach the hub: the answer is still pending. */
  keep: {from: ['withdrawing'], to: 'saved'},
  seen: {from: ['saved', 'sent', 'failed', 'withdrawn'], to: null},
  discard: {from: ['failed'], to: null},
};
export const allowed = (move: Move, phase: Phase | null) => MOVES[move].from.includes(phase);

/** The answer a card folds over, or nothing when the card is open. */
export function folded(item: Item, mine?: Answer): {answer: string; approve: boolean; held?: string; until?: string; avoidable?: boolean | null} | null {
  if (mine?.phase === 'failed') return null;
  if (mine?.phase === 'withdrawn' && item.pending?.held === mine.held) return null;
  if (mine && mine.phase !== 'withdrawn' && mine.phase !== 'late') return mine;
  return item.pending ?? null;
}

export type Deps = {
  /** Rejects when the hub did not save the press; the message is what to tell the person. */
  post: (press: Press) => Promise<Reply>;
  undo: (ask: string, held: string) => Promise<Undone>;
  /** Failed presses survive a reload. */
  keep?: (answers: Readonly<Record<string, Answer>>) => void;
  kept?: Record<string, Answer>;
  now?: () => number;
};

/** A press the hub read and refused: the message is its reason. */
export class Refusal extends Error {}

/** The hub's reason says that the question has its answer. */
export const isAnsweredAlready = (reason: string) =>
  /^\S+ is already (answered|answered \(".*"\).*)$/s.test(reason) || reason.startsWith('the held answer changed since the card loaded');

const UNCONFIRMED = 'The page closed before the hub confirmed it.';
const said = (error: unknown) => (error instanceof Error ? error.message : String(error));

export function answerStore({post, undo, keep, kept = {}, now = Date.now}: Deps) {
  // A press the last page never heard about reads as failed; the board clears it if it arrived.
  let all: Readonly<Record<string, Answer>> = Object.fromEntries(
    Object.entries(kept).map(([ask, a]) => [ask, a.phase === 'saving' ? {...a, phase: 'failed' as const, error: UNCONFIRMED} : a]),
  );
  const listeners = new Set<() => void>();
  let attempts = Object.values(all).reduce((most, a) => Math.max(most, a.attempt), 0);
  /** Signing out: what is still on the wire has nobody to tell. */
  let generation = 0;

  const set = (next: Readonly<Record<string, Answer>>) => {
    all = next;
    keep?.(Object.fromEntries(Object.entries(all).filter(([, a]) => a.phase === 'failed' || a.phase === 'saving')));
    listeners.forEach(tell => tell());
  };
  /** Makes `move` if the table has it; `attempt` refuses the late word of an older press. */
  const make = (ask: string, move: Move, change: Partial<Answer> = {}, attempt?: number): boolean => {
    const was = all[ask];
    if (!allowed(move, was?.phase ?? null) || (attempt !== undefined && was?.attempt !== attempt)) return false;
    const to = MOVES[move].to;
    const next = {...all};
    change = {...change, heardAt: now()};
    if (to === null) delete next[ask];
    else next[ask] = {...(was as Answer), ...change, phase: to};
    set(next);
    return true;
  };

  return {
    get: () => all,
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => void listeners.delete(listener);
    },
    press(press: Press): boolean {
      if (!allowed('press', all[press.ask]?.phase ?? null)) return false;
      const attempt = ++attempts;
      const born = generation;
      set({...all, [press.ask]: {...press, phase: 'saving', attempt}});
      post(press).then(
        reply => {
          if (born !== generation) return;
          if (reply.kind === 'sent') make(press.ask, 'sent', {}, attempt);
          else if (reply.kind === 'held') make(press.ask, 'held', {held: reply.held, until: reply.until}, attempt);
          else make(press.ask, 'held', {...reply.pending, avoidable: reply.pending.avoidable ?? undefined, approve: !!reply.pending.approve, isOthers: reply.pending.answer !== press.answer || !!reply.pending.approve !== press.approve}, attempt);
        },
        (error: unknown) => {
          if (born === generation) make(press.ask, 'fail', {error: said(error), final: error instanceof Refusal}, attempt);
        },
      );
      return true;
    },
    undo(ask: string, pending: {answer: string; approve: boolean; held?: string; until?: string}) {
      const was = all[ask];
      const {held} = pending;
      if (held === undefined || !allowed('undo', was?.phase ?? null)) return;
      const attempt = was?.attempt ?? ++attempts;
      const born = generation;
      const {answer, approve, until} = pending;
      set({...all, [ask]: {...was, ask, answer, approve, held, until, attempt, phase: 'withdrawing', error: undefined}});
      undo(ask, held).then(
        reply => {
          if (born !== generation) return;
          if (reply.kind === 'undone') make(ask, 'undone', {}, attempt);
          else make(ask, 'late', {answer: reply.answer ?? answer}, attempt);
        },
        (error: unknown) => {
          if (born === generation) make(ask, 'keep', {error: said(error)}, attempt);
        },
      );
    },
    discard: (ask: string) => void make(ask, 'discard'),
    /**
     * `askedAt` is when the board's last answered poll began. One begun after the hub's reply is the
     * truth, but for a failed Undo still pending there, which stays said. An older one may not know yet.
     */
    seen(inbox: Item[], askedAt: number) {
      for (const {id, answer, pending} of inbox) {
        const mine = all[id];
        if (!mine) continue;
        const isNewer = mine.heardAt !== undefined && askedAt > mine.heardAt;
        const isShown = mine.held !== undefined && pending?.held === mine.held;
        const isSeen =
          mine.phase === 'failed'
            ? [pending, answer].some(a => a?.answer === mine.answer && !!a.approve === mine.approve)
            : mine.phase === 'saved'
              ? mine.error === undefined ? isShown || isNewer : !isShown && isNewer
              : (mine.phase === 'sent' || mine.phase === 'withdrawn') && isNewer;
        if (isSeen) make(id, 'seen');
      }
    },
    /** Signing out forgets what this page knew; the hub keeps what it saved. */
    clear() {
      generation += 1;
      set({});
    },
  };
}
