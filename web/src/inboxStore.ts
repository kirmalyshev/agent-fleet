// What the Inbox keeps: presses on their way, drafts and the filter. Drafts and unsaved
// presses survive a reload.
import {useSyncExternalStore} from 'react';
import {answerStore, type Answer, type Press, type Reply, type Undone} from './answers.ts';
import {TOKEN, load, save, TEAMS} from './storage.ts';
import {askBoard} from './useBoard.ts';

/** The task field's place among the presses and the drafts (#1496); an ask's id is never this. */
export const NEW_TASK = 'new-task';

const DRAFTS = 'agent-fleet-inbox-cards';
const UNSAVED = 'agent-fleet-inbox-presses';

function read<T>(key: string): Record<string, T> {
  try {
    return JSON.parse(load(key) ?? '{}') as Record<string, T>;
  } catch {
    return {};
  }
}
const write = (key: string, value: object) => save(key, Object.keys(value).length ? JSON.stringify(value) : null);

type Said = {error?: string; held?: string; until?: string; answer?: string; pending?: {answer: string; held: string; until: string}};

/** `keepalive` lets the request outlive a page that is closed in the same second. */
async function call(path: string, body: object): Promise<{status: number; said: Said}> {
  askBoard();
  const reply = await fetch(path, {
    method: 'POST',
    headers: {Authorization: `Bearer ${load(TOKEN)}`, 'Content-Type': 'application/json'},
    body: JSON.stringify(body),
    keepalive: true,
    signal: AbortSignal.timeout(30_000),
  })
    .catch(() => {
      throw new Error('The hub is unreachable.');
    })
    // Asked a moment later: only a board asked after the reply was heard says what came of it.
    .finally(() => setTimeout(askBoard, 5));
  return {status: reply.status, said: (await reply.json().catch(() => ({}))) as Said};
}
const refusal = (status: number, said: Said) => new Error(said.error || `The hub answered ${status}.`);

/** A task for the fleet: the hub takes one press once, and picks who gets it. */
async function give({press, answer}: Press): Promise<Reply> {
  const {status, said} = await call('/board/task', {press, text: answer});
  if (status !== 200) throw refusal(status, said);
  taskArrived(answer);
  return {kind: 'sent'};
}

async function post(press: Press): Promise<Reply> {
  if (press.ask === NEW_TASK) return give(press);
  // The hub holds it for Undo; one that does not (a rollback past #1276) sends it at once.
  const {status, said} = await call('/board/answer', {...press, hold: true});
  if (status === 409 && said.pending) return {kind: 'other', pending: said.pending};
  if (status !== 200) throw refusal(status, said);
  return said.held && said.until ? {kind: 'held', held: said.held, until: said.until} : {kind: 'sent'};
}

async function undo(ask: string, held: string): Promise<Undone> {
  const {status, said} = await call('/board/undo', {ask, held});
  if (status === 409) return {kind: 'late', answer: said.answer};
  if (status !== 200) throw refusal(status, said);
  return {kind: 'undone'};
}

export const answers = answerStore({post, undo, kept: read<Answer>(UNSAVED), keep: unsaved => write(UNSAVED, unsaved)});

/** One card's unsent state. `note` is the option waiting for its note. */
export type Card = {draft?: string; note?: string; isConfirming?: boolean; isChanging?: boolean};
/** `open` holds which columns and questions a person opened or closed. */
type Kept = {filter: string; cards: Readonly<Record<string, Card>>; open: Readonly<Record<string, boolean>>};

let kept: Kept = {filter: '', cards: read<Card>(DRAFTS), open: {}};
const listeners = new Set<() => void>();
const set = (next: Kept) => {
  kept = next;
  write(DRAFTS, kept.cards);
  listeners.forEach(tell => tell());
};
const subscribe = (listener: () => void) => {
  listeners.add(listener);
  return () => void listeners.delete(listener);
};

export const setFilter = (filter: string) => set({...kept, filter});
export const setOpen = (key: string, isOpen: boolean) => set({...kept, open: {...kept.open, [key]: isOpen}});
export const setCard = (ask: string, change: Card) => set({...kept, cards: {...kept.cards, [ask]: {...kept.cards[ask], ...change}}});
export const cardOf = (ask: string): Card => kept.cards[ask] ?? {};

/** The hub has `text`: the field empties, unless something else was typed since. */
export function taskArrived(text: string) {
  if (cardOf(NEW_TASK).draft?.trim() === text) setCard(NEW_TASK, {draft: ''});
}

/** A card's state goes with an ask that left the Inbox, or that is answered with nothing under way. */
export function prune(inbox: {id: string; answer?: unknown}[]) {
  const open = new Set(inbox.filter(i => !i.answer).map(i => i.id));
  const listed = new Set(inbox.map(i => i.id));
  // A press on its way keeps the note: Undo of a change brings it back.
  const stays = ([ask, card]: [string, Card]) => ask === NEW_TASK || open.has(ask) || (listed.has(ask) && (card.isChanging || answers.get()[ask] !== undefined));
  const cards = Object.entries(kept.cards);
  if (!cards.every(stays)) set({...kept, cards: Object.fromEntries(cards.filter(stays))});
}

/** Signing out forgets all of it; what the hub saved stays saved. */
export function forget() {
  answers.clear();
  save(TEAMS, null);
  set({filter: '', cards: {}, open: {}});
}

export const useKept = () => useSyncExternalStore(subscribe, () => kept);
export const useAnswers = () => useSyncExternalStore(answers.subscribe, answers.get);
