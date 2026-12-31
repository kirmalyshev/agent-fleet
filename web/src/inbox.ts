import {formatted, type Command} from './command.ts';
export type {Command};
// The Inbox's logic. No DOM here.

export type Ask = {
  by: string;
  task?: string | null;
  question: string;
  options?: string[];
  recommendation?: string | null;
  context?: string | null;
  /** A host's own card: `<cause>@<host>`. */
  cause?: string | null;
  note_options?: string[];
  not_urgent?: boolean;
  /** The agent it is for; absent: the person. */
  addressee?: string | null;
  /** The rule by which this is the operator's decision, and why it applies (#1741). */
  rule?: string | null;
  why?: string | null;
  since: string;
};
/** An answer the hub holds until `until`; Undo withdraws it. */
export type Pending = {answer: string; approve: boolean; held: string; until: string; avoidable?: boolean | null};
/** The agent running the work the question is about, and that work (#1252). */
export type Lead = {agent: string; title?: string | null; url?: string | null; reference?: string | null};
export type Answered = {answer: string; approve?: boolean; avoidable?: boolean | null; acked?: string | null; at?: string; hold?: {until: string} | null};
/** The asker is down with nobody in its place (#1415): `to` gets the answer, `finished` its task. */
export type Gone = {to?: string | null; finished?: boolean};
/** `holder`: who has the answer now, the asker or the lead or root it was handed on to (#1350). */
/** `send_back`: the hub offers to send it back, to who then decides (#2881); `goal` and `rules`
 *  (the project with a Rules screen) are its links. An older hub sends none of the three. */
export type Item = {id: string; lead?: Lead | null; ask: Ask; blocks?: boolean; answer?: Answered | null; holder?: string | null; pending?: Pending | null; gone?: Gone | null; send_back?: string | null; goal?: {id: string; text: string} | null; rules?: string | null;
  /** Not from the hub's board: the page's copy of a card an open change keeps (#3114). */
  isKept?: true};

/** Why the operator is asked (#1741): the rule and the sentence, or `null` with neither. */
export function whyYou({rule, why}: Ask): {rule?: string; why?: string} | null {
  const said = {rule: rule?.trim() || undefined, why: why?.trim() || undefined};
  return said.rule || said.why ? said : null;
}

/** What "Send it back" answers; the hub knows the card by it and tells the asker what to do (#2881). */
export const SENT_BACK = 'Decide this yourself';
/** How the answer of a question passed on begins when its card is sent back; it names who decides. */
export const SENT_BACK_FOR = 'Sent back: ';
/** Whether an answer is a card sent back, not the same words typed. */
export const isSentBack = (a: {answer: string; avoidable?: boolean | null}) => !!a.avoidable && (a.answer.startsWith(SENT_BACK) || a.answer.startsWith(SENT_BACK_FOR));
/** A choice as the person reads it back (#2881): they pressed "Send it back", not the words the asker gets. */
export const asPressed = (a: {answer: string; avoidable?: boolean | null}) => (isSentBack(a) ? a.answer.replace(SENT_BACK, 'Send it back') : a.answer);

/** The hub's Undo time, for an answer it sent without holding it. */
const UNDO_MS = 5000;

/** An answered card leaves when the Undo time is over and an agent has taken the answer (#1350). */
function isOver({ask, answer, pending}: Item, now: number): boolean {
  if (!answer?.acked || pending) return false;
  // The one card about the old worktrees (#2968) comes once: own words delete nothing, so it can
  // be changed to its option for as long as the hub has it, 30 days.
  if (oldTrees(ask) && !ask.options?.includes(answer.answer)) return false;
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

/** Nothing to answer and nothing just answered, whatever the filter says: the prompt is the page (#1535). */
export function isEmptyInbox(inbox: Item[], now: number, busy: (id: string) => boolean): boolean {
  const {live, sent} = inboxItems(inbox, '', now, busy);
  return !live.length && !sent.length;
}

/**
 * The order a person answers in (#1239): what blocks work, then oldest; "not urgent" apart, and
 * apart from both what nothing waits on and whose asker is gone (#1415).
 */
export function inboxOrder(live: Item[]): {now: Item[]; later: Item[]; gone: Item[]} {
  const by = (x: Item, y: Item) => Number(y.blocks === true) - Number(x.blocks === true) || Date.parse(x.ask.since) - Date.parse(y.ask.since);
  const isGone = (i: Item) => !!i.gone && !i.blocks;
  const here = live.filter(i => !isGone(i)).sort(by);
  return {now: here.filter(i => !i.ask.not_urgent), later: here.filter(i => i.ask.not_urgent), gone: live.filter(isGone).sort(by)};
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
// `owner/repo#n` as written, when it is no part of a path or a longer word.
const REF = /(?<![\w./:#@-])[A-Za-z0-9][A-Za-z0-9-]*\/[\w.-]+#\d+(?![\w-])/g;
const LINKS = new RegExp(`${URLS.source}|${REF.source}`, 'g');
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

/** The repository and number of a GitHub pull request's or issue's address. */
function githubRef(url: URL): {repo: string; n: string} | null {
  const found = url.host === 'github.com' ? /^\/([^/]+\/[^/]+)\/(?:issues|pull)\/(\d+)(?=\/|$)/.exec(url.pathname) : null;
  return found && {repo: found[1], n: found[2]};
}

/** The longest address shown as host and whole path, and the longest last part of a cut one. */
const SHORT_URL = 40;
const SHORT_TAIL = 24;

/**
 * An address as read (#1498): a GitHub pull request or issue as `#n`, with its repository when
 * `many` are named; any other as its host and a short path. What opens is the address itself.
 */
export function shortUrl(address: string, many = false): string {
  let url: URL;
  try {
    url = new URL(address);
  } catch {
    return address;
  }
  const ref = githubRef(url);
  if (ref) return `${many ? ref.repo : ''}#${ref.n}`;
  const path = url.pathname.replace(/\/+$/, '');
  if (url.host.length + path.length <= SHORT_URL) return url.host + path;
  const parts = path.split('/').slice(1);
  const last = parts.at(-1)!;
  return `${url.host}/${parts.length > 1 ? '…/' : ''}${last.length > SHORT_TAIL ? `${last.slice(0, SHORT_TAIL - 1)}…` : last}`;
}

/** Whether the texts of one card name more than one repository, by address or `owner/repo#n`. */
export function namesManyRepos(texts: (string | null | undefined)[]): boolean {
  const repos = new Set<string>();
  for (const found of texts.join('\n').matchAll(LINKS)) {
    const link = found[0];
    // The address as `linkify` cuts it: the cut can leave one that no longer parses.
    const url = link.replace(TRAIL, '');
    const repo = link.startsWith('http') ? (URL.canParse(url) ? githubRef(new URL(url))?.repo : undefined) : link.split('#')[0];
    if (repo) repos.add(repo.toLowerCase());
  }
  return repos.size > 1;
}

const CODE = /(`[^`]+`)/;
/** `change` on what stands outside backticks: code stays as written. */
const outsideCode = (text: string, change: (words: string) => string) => text.split(CODE).map((part, i) => (i % 2 ? part : change(part))).join('');

/** Text that holds no link of its own, its addresses short. */
export const shortText = (text: string, many = false) =>
  outsideCode(text, words =>
    words.replace(URLS, found => {
      const url = found.replace(TRAIL, '');
      return shortUrl(url, many) + found.slice(url.length);
    }),
  );

/** The links of a text, each address once. */
export function linksIn(text: string, many = false): {text: string; url: string}[] {
  // An address inside backticks is code, and no link.
  const links = text.split(CODE).filter((_, i) => !(i % 2)).join(' ').split('\n').flatMap(line => linkify(line, many)).filter((part): part is Required<Part> => part.url !== undefined);
  return [...new Map(links.map(link => [link.url, link])).values()];
}

/** One line of an asker's text as text and links; a `Label: <url>` line is one "Open label" link. */
export function linkify(line: string, many = false, isWholeLine = true): Part[] {
  const labelled = isWholeLine ? LABELLED.exec(line.trim()) : null;
  if (labelled) {
    const url = labelled[2].replace(TRAIL, '');
    const rest = labelled[2].slice(url.length);
    return [{text: `Open ${openLabel(labelled[1].trim())}`, url}, ...(rest ? [{text: rest}] : [])];
  }
  const parts: Part[] = [];
  let last = 0;
  for (const found of line.matchAll(LINKS)) {
    const isUrl = found[0].startsWith('http');
    const link = isUrl ? found[0].replace(TRAIL, '') : found[0];
    if (found.index > last) parts.push({text: line.slice(last, found.index)});
    // GitHub sends an issue address on to the pull request of that number.
    parts.push(isUrl ? {text: shortUrl(link, many), url: link} : {text: link, url: `https://github.com/${link.replace('#', '/issues/')}`});
    last = found.index + link.length;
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

/** The longest question that is its card's heading (#1415). */
export const SHORT_QUESTION = 160;

// A sentence ends at its mark and the space after it; "e.g. " and the like do not.
const SENTENCE_END = /(?<!(?<!\p{L})(?:e\.g|i\.e|vs|cf|approx|т\.е|т\.к|см))[.!?…]["'”’»)\]]*[ \t]+|\n/gu;

export function isShort(question: string): boolean {
  const text = question.trim();
  return text.length <= SHORT_QUESTION && !text.includes('\n') && [...text.matchAll(SENTENCE_END)].length < 2;
}

/** A card's heading: a short question itself, else its task's title, else the task's or its own id. */
export function headingOf(id: string, ask: Pick<Ask, 'question' | 'task'>, tasks?: Record<string, unknown>, many = false): string {
  if (isShort(ask.question)) return shortText(ask.question, many);
  const title = ask.task ? (tasks?.[ask.task] as {title?: string} | undefined)?.title : undefined;
  return title || ask.task?.replace(/^task:/, '') || id;
}

// `(1)` or `A)` with space around it, so `f(1)` is none; and every parenthesis, to know which are open.
const MARKS = /(?<![^\s])(?:\((\d{1,2})\)|([A-ZА-Я])\))(?=\s)|[()]|\n[ \t]*\n/g;
const LETTERS = ['ABCDEFGHIJ', 'АБВГДЕЖЗИК'];

/** Where the lists written in one line start their items: `(1) (2)`, `A) B)`, at least two in turn. */
function listStarts(text: string): number[] {
  type Mark = {at: number; end: number};
  const runs: Mark[][] = [];
  const open = new Map<number, {next: number; run: Mark[]}>();
  let depth = 0;
  for (const found of text.matchAll(MARKS)) {
    const [mark, digits, letter] = found;
    if (mark.startsWith('\n')) depth = 0;
    else if (mark === '(') depth++;
    else if (mark === ')') depth = Math.max(0, depth - 1);
    // "(see A)" closes a parenthesis: no mark.
    else if (letter && depth > 0) depth--;
    else {
      const family = digits ? 0 : LETTERS.findIndex(l => l.includes(letter)) + 1;
      const value = digits ? Number(digits) : LETTERS[family - 1]?.indexOf(letter) + 1;
      if (!value) continue;
      const item = {at: found.index, end: found.index + mark.length};
      const list = open.get(family);
      if (value === 1) {
        const run = [item];
        runs.push(run);
        open.set(family, {next: 2, run});
      } else if (list?.next === value) {
        list.run.push(item);
        list.next++;
      }
    }
  }
  // "(1) and (2)" names the items: it does not list them.
  const isList = (run: Mark[]) => run.length > 1 && !/^\s*(?:,|and|or|и|или)?\s*$/.test(text.slice(run[0].end, run[1].at));
  return runs.filter(isList).flat().map(m => m.at);
}

/** Starts a new line before a list's items and `Options:`, where the asker wrote none. */
export function breakLists(text: string): string {
  const starts = [...listStarts(text), ...[...text.matchAll(/(?<=\s)Options:/g)].map(m => m.index)].sort((a, b) => b - a);
  return starts.reduce((out, at) => {
    const before = out.slice(0, at).replace(/[ \t]+$/, '');
    return before && !before.endsWith('\n') ? `${before}\n${out.slice(at)}` : out;
  }, text);
}

const LIST_ITEM = /^(\(\d{1,2}\)|[A-ZА-Я]\)|[-•])\s+(.*)$/;
// The marks `breakLists` knows: only after such a list is the advice set apart.
const NUMBERED = /^(?:\(\d{1,2}\)|[A-ZА-Я]\))\s/;
export function listItem(line: string): {mark: string; text: string} | null {
  const found = LIST_ITEM.exec(line.trim());
  return found && {mark: found[1], text: found[2]};
}

// How an asker starts what it advises, after the last item of a list.
const ADVICE = /(?<=[.!?;]) +(?=(?:I recommend|We recommend|I suggest|Recommended:|Recommendation:|My recommendation|Рекомендую|Я рекомендую|Предлагаю) )/;

/** Gives a list air: a gap before it and its `Options:`, and one before the advice after its last item. */
function spaced(lines: string[]): string[][] {
  const last = lines.findLastIndex(line => NUMBERED.test(line.trim()));
  const out: string[][] = [[]];
  const gap = () => out.at(-1)!.length && out.push([]);
  lines.forEach((line, i) => {
    const item = listItem(line);
    const opens = /^Options:/.test(line.trim()) || (item && /^\(1\)$|^[AА]\)$/.test(item.mark) && !/^Options:\s*$/.test(lines[i - 1]?.trim() ?? ''));
    if (opens) gap();
    const [own, ...advice] = i === last ? line.split(ADVICE) : [line];
    out.at(-1)!.push(own);
    if (advice.length) {
      gap();
      out.at(-1)!.push(advice.join(' '));
    }
  });
  return out;
}

/**
 * A long question as body text (#1415): its paragraphs, and apart from them `asks`, the last
 * sentence when it ends in a question mark: what the operator answers.
 */
export function layout(question: string): {body: string[][]; asks: string | null} {
  const text = breakLists(question.replace(/\r\n?/g, '\n').trim());
  let asks: string | null = null;
  let rest = text;
  if (/\?["'”’»)\]]*$/.test(text)) {
    const ends = [...text.matchAll(SENTENCE_END)].map(m => m.index + m[0].length).filter(at => at < text.length);
    const at = ends.at(-1) ?? 0;
    const last = text.slice(at).trim();
    // Nothing to stand out from, or the last item of a list: it stays where it is. Nor is code cut in two.
    if (at && !listItem(last) && last.split('`').length % 2) {
      asks = last;
      rest = text.slice(0, at);
    }
  }
  return {body: paragraphs(rest).flatMap(spaced), asks};
}

/**
 * The host's one card about the worktrees from before the fleet (#2968): its words, and every
 * worktree `Delete` stands for. The text itself has them all, as `- <name>: <path>`, for what
 * shows it as it is. `null` for any other card, or a line that does not read so.
 */
export function oldTrees({cause, context}: Pick<Ask, 'cause' | 'context'>): {words: string; trees: {name: string; path: string}[]} | null {
  if (!cause?.startsWith('ownerless@') || !cause.endsWith('/before-fleet')) return null;
  const [words, ...rest] = (context ?? '').split('\n').filter(line => line.trim());
  const trees = rest.map(line => /^- (.+?): (\/.*)$/.exec(line));
  if (!words || !trees.length || trees.some(tree => !tree)) return null;
  return {words, trees: trees.map(tree => ({name: tree![1], path: tree![2]}))};
}

/** The asker's context as its words and, apart from them, the commands to copy (#1641, #1992). */
export function splitCommands(text: string): {words: string; commands: Command[]} {
  const {words, commands} = formatted(text);
  return {words, commands};
}

// What a reader does not see, or what reorders the text: every control, format and
// default-ignorable character, and every space but the plain one.
const HIDDEN = /(?! )[\p{Z}\p{Cc}\p{Cf}\p{Default_Ignorable_Code_Point}\u2800]/gu;

/** The command with each character a reader would not see written out as `⟨U+202E⟩`. */
export const revealed = (command: string) => command.replace(HIDDEN, c => `⟨U+${c.codePointAt(0)!.toString(16).toUpperCase().padStart(4, '0')}⟩`);
