// Every key of the board, in one table (#1560): the handler, the `?` list, the command menu and the
// hints are all drawn from it. No DOM here.
import type {Tab} from './address.ts';

/** Where a key counts. `list` is any tab that lists things, `question` a focused Inbox card, `terminal` a pane's terminal, `talk` the Panes tab, where a chord is taken before its terminal (`talk.ts`), `reading` a pane read back (`PaneTerm.tsx`). */
export type Place = 'anywhere' | 'list' | 'question' | 'terminal' | 'talk' | 'reading';
export type Does = {kind: 'menu'} | {kind: 'help'} | {kind: 'start'} | {kind: 'filter'} | {kind: 'escape'} | {kind: 'move'; step: 1 | -1} | {kind: 'open'} | {kind: 'leave'} | {kind: 'go'; tab: Tab};
export type Key = {
  place: Place;
  /** What is pressed, one after the other, as `Caps` reads it: `mod+k`. */
  press: string[];
  /** Another key that does the same. */
  or?: string;
  /** The last key of a row of keys that do the same, such as the digits. */
  to?: string;
  label: string;
  group: string;
  /** The pane's message field has it, so where there is none it is not listed. */
  isOfField?: true;
  /** Left out where the place's own component handles the key. */
  does?: Does;
};

const GO: [string, Tab, string][] = [
  ['i', 'inbox', 'Inbox'],
  ['o', 'goals', 'Goals'],
  ['p', 'panes', 'Panes'],
  ['k', 'kanban', 'Kanban'],
  ['r', 'tree', 'Tree'],
  ['a', 'agents', 'Agents'],
  ['u', 'rules', 'Rules'],
  ['w', 'worktrees', 'Worktrees'],
  ['t', 'tasks', 'Tasks'],
  ['s', 'resources', 'Resources'],
  ['f', 'findings', 'Findings'],
  ['n', 'stats', 'Stats'],
  ['l', 'flow', 'Flow'],
  ['d', 'doorbells', 'Doorbells'],
  ['h', 'hosts', 'Hosts'],
];

export const KEYS: Key[] = [
  {place: 'anywhere', press: ['mod+k'], label: 'Command menu', group: 'Anywhere', does: {kind: 'menu'}},
  {place: 'anywhere', press: ['?'], label: 'All keys', group: 'Anywhere', does: {kind: 'help'}},
  {place: 'anywhere', press: ['c'], label: 'Start new', group: 'Anywhere', does: {kind: 'start'}},
  {place: 'anywhere', press: ['/'], label: 'Filter this tab', group: 'Anywhere', does: {kind: 'filter'}},
  {place: 'anywhere', press: ['escape'], label: 'Close, or leave the field', group: 'Anywhere', does: {kind: 'escape'}},
  ...GO.map(([letter, tab, name]): Key => ({place: 'anywhere', press: ['g', letter], label: name, group: 'Go to', does: {kind: 'go', tab}})),
  {place: 'list', press: ['j'], or: 'down', label: 'Next item', group: 'In a list', does: {kind: 'move', step: 1}},
  {place: 'list', press: ['k'], or: 'up', label: 'Item before', group: 'In a list', does: {kind: 'move', step: -1}},
  {place: 'list', press: ['enter'], label: 'Open the marked one', group: 'In a list', does: {kind: 'open'}},
  {place: 'question', press: ['1'], to: '9', label: 'Choose an option', group: 'On a question'},
  {place: 'question', press: ['enter'], label: 'Write a note or an answer', group: 'On a question'},
  {place: 'question', press: ['y'], label: 'Copy the command', group: 'On a question'},
  {place: 'question', press: ['alt+o'], label: 'Open the pane of the agent the card names', group: 'On a question'},
  {place: 'question', press: ['mod+enter'], label: 'Send', group: 'On a question'},
  {place: 'terminal', press: ['ctrl+shift+.'], label: 'Leave the terminal', group: 'In a terminal', does: {kind: 'leave'}},
  {place: 'talk', press: ['alt+1'], to: '9', label: 'Agent by row', group: 'In Panes'},
  {place: 'talk', press: ['alt+j'], label: 'Next agent that waits for you', group: 'In Panes'},
  {place: 'talk', press: ['alt+backquote'], label: 'Back to the previous agent', group: 'In Panes'},
  {place: 'talk', press: ['alt+t'], label: 'Focus the terminal', group: 'In Panes'},
  {place: 'talk', press: ['alt+i'], label: 'Focus the composer', group: 'In Panes', isOfField: true},
  {place: 'talk', press: ['alt+u'], label: 'Read back, or jump to live', group: 'In Panes'},
  {place: 'reading', press: ['mod+f'], label: 'Find, while reading back', group: 'In Panes'},
  {place: 'talk', press: ['alt+/'], label: 'All keys, from the terminal too', group: 'In Panes'},
  {place: 'talk', press: ['alt+d'], label: 'Split right, on a wide screen', group: 'In Panes'},
  {place: 'talk', press: ['alt+shift+d'], label: 'Split down', group: 'In Panes'},
  {place: 'talk', press: ['alt+['], label: 'Split before', group: 'In Panes'},
  {place: 'talk', press: ['alt+]'], label: 'Next split', group: 'In Panes'},
  {place: 'talk', press: ['alt+w'], label: 'Close the split', group: 'In Panes'},
];

/** The key that does `kind`, or goes to `tab`. */
export const keyFor = (kind: Does['kind'], tab?: Tab) => KEYS.find(k => k.does?.kind === kind && (tab === undefined || (k.does as {tab?: Tab}).tab === tab));

/** As words, for a sentence: `ctrl+shift+.` is `Ctrl+Shift+.`. */
export const spoken = (press: string) => press.split('+').map(part => part[0].toUpperCase() + part.slice(1)).join('+');

/** What of a `keydown` is read. */
export type Press = {key: string; code: string; ctrlKey: boolean; metaKey: boolean; altKey: boolean; shiftKey: boolean; repeat: boolean; isComposing: boolean};
/** Where the focus is: a `dialog` is open, or it is in a `field`, a `terminal`, or elsewhere. */
export type Focus = 'page' | 'field' | 'terminal' | 'dialog';

/**
 * The key as the table names it: the Latin letter typed, or with a layout that has none, the one
 * printed where the key sits, so the same keys work without switching.
 */
export function named({key, code}: Pick<Press, 'key' | 'code'>): string {
  if (key === 'Escape') return 'escape';
  if (key === 'Enter') return 'enter';
  if (key === 'ArrowDown') return 'down';
  if (key === 'ArrowUp') return 'up';
  if (/^[a-z]$/i.test(key)) return key.toLowerCase();
  if (/^\p{L}$/u.test(key)) return /^Key([A-Z])$/.exec(code)?.[1].toLowerCase() ?? key;
  // Such a layout types a full stop or a comma where `/` and `?` sit.
  if (code === 'Slash' && key === '.') return '/';
  if (code === 'Slash' && key === ',') return '?';
  return key;
}

/** `G` has been pressed, and until when the next letter still belongs to it. */
export type Waiting = {first: string; until: number} | null;
const WAIT_MS = 1500;

/** What a press does, and what it leaves waiting. `null` for both: the key is not the board's. */
export function read(press: Press, focus: Focus, waiting: Waiting, now: number, isMac: boolean): {does: Does | null; waiting: Waiting; isTaken: boolean} {
  const nothing = {does: null, waiting: null, isTaken: false};
  // A modifier on its own, on the way to the next key.
  if (['Shift', 'Control', 'Alt', 'Meta', 'CapsLock'].includes(press.key)) return {...nothing, waiting};
  if (press.isComposing) return nothing;
  const name = named(press);
  // Held, only the mark goes on moving.
  const done = (does: Does) => ({does: press.repeat && does.kind !== 'move' ? null : does, waiting: null, isTaken: true});

  if (focus === 'terminal') {
    const leaves = press.ctrlKey && press.shiftKey && !press.altKey && !press.metaKey && press.code === 'Period';
    return leaves ? done({kind: 'leave'}) : nothing;
  }
  const mod = isMac ? press.metaKey && !press.ctrlKey : press.ctrlKey && !press.metaKey;
  if (mod && name === 'k' && !press.altKey && !press.shiftKey) return done({kind: 'menu'});
  if (press.ctrlKey || press.metaKey || press.altKey) return nothing;
  if (name === 'escape') {
    // A dialog closes itself; a waiting `G` is what is on top.
    if (focus === 'dialog') return nothing;
    return waiting ? {...nothing, isTaken: true} : done({kind: 'escape'});
  }
  if (focus !== 'page') return nothing;
  // Shift makes another key of a letter; `?` is typed with it.
  if (press.shiftKey && /^[a-z]$/.test(name)) return nothing;
  const sequence = waiting && now < waiting.until ? [waiting.first, name] : [name];
  const here = KEYS.filter(k => k.place === 'anywhere' || k.place === 'list');
  const hit = here.find(k => k.press.join(' ') === sequence.join(' ') || (sequence.length === 1 && k.or === name));
  // A held key that does not move is left to the browser, and starts no `G`.
  if (press.repeat && hit?.does?.kind !== 'move') return nothing;
  if (hit) return done(hit.does!);
  if (sequence.length === 1 && here.some(k => k.press.length > 1 && k.press[0] === name)) {
    return {does: null, waiting: {first: name, until: now + WAIT_MS}, isTaken: true};
  }
  return nothing;
}
