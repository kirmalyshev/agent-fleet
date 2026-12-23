// The Inbox's logic. No DOM here.

export type Ask = {
  by: string;
  task?: string | null;
  question: string;
  options?: string[];
  recommendation?: string | null;
  context?: string | null;
  note_options?: string[];
  not_urgent?: boolean;
  since: string;
};
/** An answer the hub holds until `until`; Undo withdraws it. */
export type Pending = {answer: string; approve: boolean; held: string; until: string};
/** The agent running the work the question is about, and that work (#1252). */
export type Lead = {agent: string; title?: string | null; url?: string | null; reference?: string | null};
export type Answered = {answer: string; approve?: boolean; acked?: string | null; at?: string; hold?: {until: string} | null};
/** `holder`: who has the answer now, the asker or the lead or root it was handed on to (#1350). */
export type Item = {id: string; lead?: Lead | null; ask: Ask; blocks?: boolean; answer?: Answered | null; holder?: string | null; pending?: Pending | null};

/** The hub's Undo time, for an answer it sent without holding it. */
const UNDO_MS = 5000;

/** An answered card leaves when the Undo time is over and an agent has taken the answer (#1350). */
function isOver({answer, pending}: Item, now: number): boolean {
  if (!answer?.acked || pending) return false;
  return now >= (answer.hold ? Date.parse(answer.hold.until) : Date.parse(answer.at ?? answer.acked) + UNDO_MS);
}

/**
 * The cards the filter leaves: the open ones, and the answered ones still shown. `now` is the
 * hub's clock. `busy` keeps a card this page still has something to say or do about.
 */
export function inboxItems(inbox: Item[], filter: string, now: number, busy: (id: string) => boolean = () => false): {live: Item[]; sent: Item[]} {
  const wanted = filter.trim().toLowerCase();
  const items = inbox.filter(i => !wanted || [i.ask.by, i.ask.question, i.ask.task].join(' ').toLowerCase().includes(wanted));
  return {
    live: items.filter(i => !i.answer),
    sent: items.filter(i => i.answer && (!isOver(i, now) || busy(i.id))),
  };
}

/** The order a person answers in (#1239): what blocks work, then oldest; "not urgent" apart. */
export function inboxOrder(live: Item[]): {now: Item[]; later: Item[]} {
  const by = (x: Item, y: Item) => Number(y.blocks === true) - Number(x.blocks === true) || Date.parse(x.ask.since) - Date.parse(y.ask.since);
  return {now: live.filter(i => !i.ask.not_urgent).sort(by), later: live.filter(i => i.ask.not_urgent).sort(by)};
}

/** After an answer: the next open card below the answered one, else the first open one above. */
export function pickNext(cards: {id: string; open: boolean}[], from: string): string | null {
  const at = cards.findIndex(c => c.id === from);
  const open = (c: {id: string; open: boolean}) => c.open && c.id !== from;
  return (cards.slice(at + 1).find(open) || cards.slice(0, Math.max(at, 0)).find(open))?.id ?? null;
}

/** An answer this soon after the focus moved on, or from a held key, answers a card nobody read (#1254). */
export const SETTLE_MS = 500;
export const settling = (now: number, movedAt: number, isRepeat: boolean) => isRepeat || now - movedAt < SETTLE_MS;

// An option that asks the operator to write something needs a note: it is never sent bare.
// Askers mark one by ending its label with "…", or in `note_options`; until they all do, its
// wording marks it. Each stem starts a word, so "отправка" and "справка" are not "правки".
const NOTE_WORDS = /(?<!\p{L})(?:заметк|правк|поправк|другой вариант|переделат|доработ|изменени[яй]|напиш|впиш|допиш|другое(?!\p{L})|иначе(?!\p{L})|свой вариант|свою версию|свои слова)|^\s*(?:other|changes|edit first)(?!\p{L})|(?<!\p{L})(?:edits? (?:first|needed|requested)|edit it)(?!\p{L})|(?<!\p{L})(?:changes? (?:requested|needed)|request(?:ing)? changes|needs? changes|something else|write (?:it|them|your)|your own|in the note|with a note|add a note)/iu;
// "Оставить без изменений" keeps what is there: no note.
const NO_NOTE = /(?<!\p{L})без изменени/iu;

/** `label — detail` shows on two lines; a click sends the option's full text either way. */
export function optParts(option: string): {label: string; detail: string} {
  const i = option.indexOf(' — ');
  return i < 0 ? {label: option, detail: ''} : {label: option.slice(0, i), detail: option.slice(i + 3)};
}

export function needsNote(option: string, ask?: Pick<Ask, 'note_options'>): boolean {
  if (ask?.note_options?.includes(option)) return true;
  const label = optParts(option).label.trim();
  return /(…|\.\.\.)$/.test(label) || (NOTE_WORDS.test(option) && !NO_NOTE.test(option));
}

/** The first option whose text or label is the recommendation; a bare number is its 1-based place. */
export function recommendedIndex(options: string[], recommendation?: string | null): number {
  if (!recommendation) return -1;
  const at = options.findIndex(o => o === recommendation || optParts(o).label === recommendation);
  if (at >= 0) return at;
  const n = /^\s*(\d+)\s*$/.exec(recommendation);
  return n && +n[1] >= 1 && +n[1] <= options.length ? +n[1] - 1 : -1;
}

/** The option the current answer came from: the longest, so "Deploy" never marks "Deploy — canary". */
export function currentIndex(options: string[], answer?: string): number {
  let at = -1;
  if (answer) {
    options.forEach((o, i) => {
      if ((answer === o || answer.startsWith(`${o} — `)) && (at < 0 || o.length > options[at].length)) at = i;
    });
  }
  return at;
}

const TRAIL = /[.,;:!?\]}]+$/;
const URLS = /https?:\/\/(?:[^\s<>"'()]|\([^\s<>"'()]*\))+/g;
const LABELLED = /^([^:\n]{1,60}?):\s*(https?:\/\/(?:[^\s<>"'()]|\([^\s<>"'()]*\))+)$/;

/** Only http(s) becomes a link, so a `javascript:` or `data:` URL stays text. */
export const webUrl = (url?: string | null) => /^https?:\/\//i.test(url ?? '');
export function hostOf(url: string): string {
  try {
    return new URL(url).host;
  } catch {
    return url;
  }
}

export type Part = {text: string; url?: string};
const openLabel = (l: string) => (/^[A-Z][a-z]/.test(l) ? l[0].toLowerCase() + l.slice(1) : l);

/** One line of an asker's text as text and links; a `Label: <url>` line is one "Open label" link. */
export function linkify(line: string): Part[] {
  const labelled = LABELLED.exec(line.trim());
  if (labelled) {
    const url = labelled[2].replace(TRAIL, '');
    const rest = labelled[2].slice(url.length);
    return [{text: `Open ${openLabel(labelled[1].trim())}`, url}, ...(rest ? [{text: rest}] : [])];
  }
  const parts: Part[] = [];
  let last = 0;
  for (const found of line.matchAll(URLS)) {
    const url = found[0].replace(TRAIL, '');
    if (found.index > last) parts.push({text: line.slice(last, found.index)});
    parts.push({text: url, url});
    last = found.index + url.length;
  }
  if (last < line.length) parts.push({text: line.slice(last)});
  return parts;
}

/** The asker's paragraphs (a blank line between them), each as its lines. */
export const paragraphs = (text?: string | null): string[][] =>
  (text ?? '').split(/\n[ \t]*\n+/).filter(p => p.trim()).map(p => p.trim().split('\n'));

export const urlsIn = (text: string): string[] => (text.match(URLS) ?? []).map(u => u.replace(TRAIL, ''));

/** An option's URLs render once, as links under the list: stripped from the text its row shows. */
export function deurl(text: string): string {
  const stripped = text
    .replace(URLS, '')
    .replace(/\s+([.,;:!?])/g, '$1')
    .replace(/\(\s*\)|\[\s*\]/g, '')
    .replace(/[ \t]{2,}/g, ' ')
    .replace(/^[\s)\].,;:]+|[\s,;:(\[–—-]+$/g, '')
    .trim();
  return stripped || text;
}

/** A pull request or issue reads as `owner/repo#n`; any other address as its host. */
export function refLabel(url: string): string {
  const found = /^https?:\/\/[^/]+\/([^/]+\/[^/]+)\/(?:issues|pull)\/(\d+)/.exec(url);
  return found ? `${found[1]}#${found[2]}` : hostOf(url);
}
