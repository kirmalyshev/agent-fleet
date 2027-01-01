// What the Inbox keeps: presses on their way, drafts and the filter. Drafts and unsaved
// presses survive a reload.
import {useEffect, useMemo, useSyncExternalStore} from 'react';
import {MAX_FILES, composed, moved, type Attached, type Move} from './attach.ts';
import {Refusal, answerStore, type Answer, type Press, type Reply, type Undone} from './answers.ts';
import {TOKEN, TEAMS, load, save} from './storage.ts';
import {attached, forgetFile, upload} from './upload.ts';
import {askBoard, type Live} from './useBoard.ts';
import type {Board} from './board.ts';
import type {Item} from './inbox.ts';

/** The task field's place among the presses and the drafts (#1496); an ask's id is never this. */
export const NEW_TASK = 'new-task';
/** A repository row's place among the presses (#1902); `Start new`'s text stays its own. */
export const SETUP = 'setup:';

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
/** Writes what this tab changed from `was` to `now` into what is stored: another tab's stays. */
function writeChanged<T>(key: string, was: Readonly<Record<string, T>>, now: Readonly<Record<string, T>>) {
  const changed = Object.keys({...was, ...now}).filter(id => was[id] !== now[id]);
  if (!changed.length) return;
  const stored = read<T>(key);
  for (const id of changed) {
    if (id in now) stored[id] = now[id];
    else delete stored[id];
  }
  write(key, stored);
}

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
const refusal = (status: number, said: Said) => new ([400, 403, 404, 409].includes(status) ? Refusal : Error)(said.error || `The hub answered ${status}.`);

/** A task for the fleet: the hub takes one press once, and picks who gets it. */
async function give({press, answer, withoutQuestions}: Press): Promise<Reply> {
  const {status, said} = await call('/board/task', {press, text: answer, ...(withoutQuestions && {without_questions: true})});
  if (status !== 200) throw refusal(status, said);
  taskArrived(answer);
  return {kind: 'sent'};
}

/** Clears a sent task from the list (#1971): the work goes on. */
export async function dismissTask(id: string) {
  const {status, said} = await call('/board/dismiss', {id});
  if (status !== 200) throw refusal(status, said);
}

/** The person says an answer given from a chat was not theirs: the question is asked again (#2192). */
export async function retakeAsk(ask: string) {
  const {status, said} = await call('/board/retake', {ask});
  if (status !== 200) throw refusal(status, said);
}

async function post(press: Press): Promise<Reply> {
  if (press.ask === NEW_TASK || press.ask.startsWith(SETUP)) return give(press);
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

let unsavedWas: Readonly<Record<string, Answer>> = read<Answer>(UNSAVED);
export const answers = answerStore({
  post,
  undo,
  kept: unsavedWas,
  keep: unsaved => {
    writeChanged(UNSAVED, unsavedWas, unsaved);
    unsavedWas = unsaved;
  },
});

/** One card's unsent state. `note` is the option waiting for its note. */
/** `beside`: the field of a question between agents (#2823), which the Inbox does not list: its words
 *  stay until the hub has them. */
export type Card = {beside?: true; draft?: string; files?: Attached[]; note?: string; isChanging?: boolean; send?: Sending; sent?: string[]; known?: string; why?: string; base?: {version: number; text: string; known?: string}; at?: number;
  /** The card as last read while its change is open (#3114): beside the draft, so both outlast the
   *  hub's list and a reload. */
  was?: Was};
export type Was = {item: Item; pictures?: string[]};
/** A pane composer's message (#1465): on its way, or not known to have arrived, and why. */
/** `since`: when it was refused at a prompt, for a state read after it to lift the note. */
export type Sending = {at: 'sending'} | {at: 'failed'; why: string; isBlocked?: boolean; since?: number};

/** The place of words typed beside a goal or a note among the drafts (#2724): `draft`, and for a
 *  goal's reword `known`, `why` and the version they were written on. */
export const wordsPlace = (field: 'reword' | 'no' | 'missing' | 'note' | 'say', ...ids: string[]) => ['words', field, ...ids].join(':');
/** The oldest go: a proposal somebody else answered leaves its words with nothing to show them. */
const MOST_WORDS = 20;

/** A pane composer's place among the drafts; an ask's id never starts so. */
export const paneField = (agent: string) => `pane:${agent}`;
export const UNCONFIRMED = 'it is not confirmed that it reached the pane. Check the pane before you send it again';
/** `open` holds which columns and questions a person opened or closed. */
type Kept = {filter: string; cards: Readonly<Record<string, Card>>; open: Readonly<Record<string, boolean>>};

/** An upload the last page did not see the end of has failed: its file went with that page. */
function reread(cards: Record<string, Card>) {
  for (const card of Object.values(cards)) {
    card.files = card.files?.map(file => moved(file, {do: 'fail', error: 'the page closed before it was uploaded; attach it again'}));
    if (card.send?.at === 'sending') card.send = {at: 'failed', why: UNCONFIRMED};
  }
  return cards;
}

/** The filter and what was opened, kept for this tab, so a refresh brings them back (#1963). */
const VIEW = 'agent-fleet-view';
function view(): Pick<Kept, 'filter' | 'open'> {
  try {
    const {filter = '', open = {}} = JSON.parse(sessionStorage.getItem(VIEW) ?? '{}') as Partial<Kept>;
    return {filter, open};
  } catch {
    return {filter: '', open: {}};
  }
}

let kept: Kept = {...view(), cards: reread(read<Card>(DRAFTS))};
const listeners = new Set<() => void>();
const set = (next: Kept) => {
  next = {...next, cards: withCopies(next.cards)};
  writeChanged(DRAFTS, kept.cards, next.cards);
  kept = next;
  try {
    sessionStorage.setItem(VIEW, JSON.stringify({filter: kept.filter, open: kept.open}));
  } catch {
    // Kept while the page lives.
  }
  listeners.forEach(tell => tell());
};
const subscribe = (listener: () => void) => {
  listeners.add(listener);
  return () => void listeners.delete(listener);
};

/** A change of an answer that is not over: words or files in its field, or a press that is on its way,
 *  was refused, or is held by the hub with no board read since that says so. */
const UNDER_WAY: ReadonlySet<Answer['phase']> = new Set(['saving', 'failed', 'saved', 'withdrawing']);
const isUnsent = (card: Card, mine?: Answer) => (!!mine && UNDER_WAY.has(mine.phase)) || (!!card.isChanging && !!(card.draft?.trim() || card.files?.length));

/** An emptied field keeps its copy while the person is still in the card: clearing the words to type
 *  them anew must not close it under the caret. It makes no copy of a card with nothing typed. */
const isKeptFor = (id: string, card: Card, mine?: Answer) => isUnsent(card, mine) || (!!card.was && !!card.isChanging && focusedCard() === id);
/** The id of the card the focus is in; on a goal's page an open field's card says it otherwise. */
function focusedCard() {
  const host = globalThis.document?.activeElement?.closest<HTMLElement>('[data-card], [data-answering]');
  return host?.dataset.card ?? host?.dataset.answering;
}

/** The cards of the hub's board as last read. */
let listed = new Map<string, Was>();
/** Each card with an unsent change or press has the newest copy of it, and no other card has one. A
 *  press on an option leaves a card nothing else, so the presses are asked too. */
function withCopies(cards: Kept['cards']): Kept['cards'] {
  let next: Record<string, Card> | undefined;
  for (const id of new Set([...Object.keys(cards), ...Object.keys(answers.get())])) {
    const card = cards[id] ?? {};
    // Another tab's: its press may be unknown here, so only that tab removes the copy.
    if (theirs.has(id)) continue;
    const was = isKeptFor(id, card, answers.get()[id]) ? (listed.get(id) ?? card.was) : undefined;
    if (was === card.was || JSON.stringify(was) === JSON.stringify(card.was)) continue;
    next ??= {...cards};
    const {was: _, ...rest} = card;
    next[id] = was ? {...rest, was} : rest;
  }
  return next ?? cards;
}
function boardRead({inbox = [], images = {}}: Board) {
  // Open ones too: a first answer can fail here while it is answered elsewhere and long over before
  // the next read. A pending answer is the hub's alone: kept, it would be on its way for good.
  listed = new Map(inbox.map(({pending: _, ...item}) => [item.id, {item, pictures: images[item.id]}]));
  redoCopies();
}
// A press is copied as it is made: the next board may list its card no more.
answers.subscribe(redoCopies);
/** Writes the copies anew where what keeps one has changed without a word typed. */
function redoCopies() {
  if (withCopies(kept.cards) !== kept.cards) set(kept);
}
// The person left a card: asked a moment later, when the focus is where it went.
globalThis.window?.addEventListener('focusout', () => setTimeout(redoCopies));

/** `board` with the cards it no longer lists whose change or press is unsent, each where the hub had
 *  it (by id). Each says `isKept`, and nothing counts one as open. */
function withUnsent(board: Board, gone: Was[]): Board {
  if (!gone.length) return board;
  const inbox = [...(board.inbox ?? [])];
  const images = {...board.images};
  for (const {item, pictures} of gone) {
    const after = inbox.findIndex(other => other.id > item.id);
    inbox.splice(after < 0 ? inbox.length : after, 0, {...item, isKept: true});
    if (pictures) images[item.id] = pictures;
  }
  return {...board, inbox, images};
}

/** The board as every screen reads it: a card with an unsent change stays until the change is sent,
 *  cancelled or emptied, though the hub lists it no longer (#3114). */
export function useUnsentKept(live: Live): Live {
  const {cards} = useKept();
  const mine = useAnswers();
  useEffect(() => {
    if (live.data) boardRead(live.data);
  }, [live.data]);
  const there = new Set((live.data?.inbox ?? []).map(item => item.id));
  const gone = Object.entries(cards).filter(([id, card]) => card.was && !there.has(id) && isKeptFor(id, card, mine[id]));
  const data = useMemo(() => live.data && withUnsent(live.data, gone.map(([, card]) => card.was!)), [live.data, gone.map(([id]) => id).join(' ')]);
  return data === live.data ? live : {...live, data};
}

/** Cards written in another tab that this tab's board has not listed: it may be an older board,
 *  so it does not drop them. */
const theirs = new Set<string>();
const parsed = (value: string | null): Record<string, Card> => {
  try {
    return JSON.parse(value ?? '{}') as Record<string, Card>;
  } catch {
    return {};
  }
};
/** Takes in the cards another tab changed, and no other: as they are stored now, so that two tabs
 *  writing at once end the same. What that tab has on its way stays its own: only it hears the end,
 *  and it may close before it does. */
globalThis.window?.addEventListener('storage', event => {
  if (event.key !== DRAFTS) return;
  const was = parsed(event.oldValue);
  const now = parsed(event.newValue);
  const stored = read<Card>(DRAFTS);
  const cards = {...kept.cards};
  for (const id of Object.keys({...was, ...now})) {
    if (JSON.stringify(was[id]) === JSON.stringify(now[id])) continue;
    if (id in stored) {
      const {send, ...card} = stored[id];
      const own = cards[id]?.send;
      cards[id] = {...card, send: own?.at === 'sending' ? own : send?.at === 'sending' ? undefined : send};
      theirs.add(id);
    } else delete cards[id];
  }
  kept = {...kept, cards};
  listeners.forEach(tell => tell());
});

export const setFilter = (filter: string) => set({...kept, filter});
export const setOpen = (key: string, isOpen: boolean) => set({...kept, open: {...kept.open, [key]: isOpen}});
export const setCard = (ask: string, change: Card) => {
  // Acted on here: this tab's from now on.
  theirs.delete(ask);
  set({...kept, cards: {...kept.cards, [ask]: {...kept.cards[ask], ...change}}});
};
export const cardOf = (ask: string): Card => kept.cards[ask] ?? {};

/** Keeps the words of one place, or with `null` forgets them. Nothing sends them but a press. */
export function keepWords(place: string, words: Card | null) {
  const cards = {...kept.cards};
  delete cards[place];
  if (words) cards[place] = {...words, at: Date.now()};
  const all = Object.keys(cards).filter(id => id.startsWith('words:'));
  all.sort((a, b) => (cards[b].at ?? 0) - (cards[a].at ?? 0)).slice(MOST_WORDS).forEach(id => delete cards[id]);
  set({...kept, cards});
}
/** Forgets the words the hub now has: not those typed since `sent` was read. */
export function wordsArrived(place: string, sent: Card) {
  if (kept.cards[place] && cardOf(place) === sent) keepWords(place, null);
}

/** What the card's field would send now. */
export const draftOf = (ask: string) => composed(cardOf(ask).draft ?? '', cardOf(ask).files);

/** A late word of a file that was removed, or of a card that is gone, changes nothing. */
function moveFile(field: string, key: string, move: Move) {
  const files = cardOf(field).files;
  if (files?.some(file => file.key === key)) setCard(field, {files: files.map(file => (file.key === key ? moved(file, move) : file))});
}

/** Adds `some` to the card's files, with `also` in the same step, and starts their uploads. */
export function attachFiles(field: string, some: File[], also?: Pick<Card, 'beside'>) {
  let {files = []} = cardOf(field);
  for (const file of some) {
    const entry = attached(file, []);
    const isOver = files.length >= MAX_FILES;
    files = [...files, isOver ? moved(entry, {do: 'fail', error: `a message takes at most ${MAX_FILES} files`}) : entry];
    setCard(field, {...also, files});
    if (!isOver) upload(entry, move => moveFile(field, entry.key, move));
  }
}

export function detachFile(field: string, key: string) {
  forgetFile(key);
  setCard(field, {files: cardOf(field).files?.filter(file => file.key !== key)});
}

/** The hub has `text`: the field empties, unless something else was typed since. */
export function taskArrived(text: string) {
  if (draftOf(NEW_TASK) !== text) return;
  cardOf(NEW_TASK).files?.forEach(file => forgetFile(file.key));
  setCard(NEW_TASK, {draft: '', files: []});
}

/** A card's state goes with an ask that left the Inbox, or that is answered with nothing under way. */
export function prune(inbox: {id: string; answer?: unknown}[]) {
  const open = new Set(inbox.filter(i => !i.answer).map(i => i.id));
  const listed = new Set(inbox.map(i => i.id));
  // A press on its way keeps the note: Undo of a change brings it back.
  // Not one with a copy: the tab that made it may have a press under way.
  listed.forEach(ask => kept.cards[ask]?.was || theirs.delete(ask));
  const stays = ([ask, card]: [string, Card]) => (card.beside && (card.draft || card.files?.length) && answers.get()[ask]?.phase !== 'sent') || theirs.has(ask) || ask === NEW_TASK || ask.startsWith('pane:') || ask.startsWith('words:') || open.has(ask) || (listed.has(ask) && (card.isChanging || answers.get()[ask] !== undefined));
  const cards = Object.entries(kept.cards);
  if (cards.every(stays)) return;
  cards.filter(entry => !stays(entry)).forEach(([, card]) => card.files?.forEach(file => forgetFile(file.key)));
  set({...kept, cards: Object.fromEntries(cards.filter(stays))});
}

/** Signing out forgets all of it; what the hub saved stays saved. */
export function forget() {
  Object.values(kept.cards).forEach(card => card.files?.forEach(file => forgetFile(file.key)));
  answers.clear();
  save(TEAMS, null);
  listed = new Map();
  set({filter: '', cards: {}, open: {}});
  // All of it, also what another tab wrote.
  save(DRAFTS, null);
  save(UNSAVED, null);
}

/** Every card as it is now, for what is no component. */
export const cards = () => kept.cards;
export const useKept = () => useSyncExternalStore(subscribe, () => kept);
export const useAnswers = () => useSyncExternalStore(answers.subscribe, answers.get);
