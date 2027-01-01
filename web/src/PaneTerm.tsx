// One pane as a terminal: xterm.js over the hub's WebSocket (#1397).
import type {Terminal} from '@xterm/xterm';
import {useEffect, useRef, useState, type ReactNode} from 'react';
import {createPortal} from 'react-dom';
import {ArrowDown, ArrowLeft, ArrowRight, ArrowUp, History as HistoryIcon, Scaling} from 'lucide-react';
import {Button} from '@astryxdesign/core/Button';
import {useMediaQuery} from '@astryxdesign/core/hooks';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {SegmentedControl, SegmentedControlItem} from '@astryxdesign/core/SegmentedControl';
import {Text} from '@astryxdesign/core/Text';
import {useToast} from '@astryxdesign/core/Toast';
import {useTheme} from '@astryxdesign/core/theme';
import {PlusMenu, Tiles, useDropTarget, useFailedFiles} from './Attach.tsx';
import {moved, type Attached, type Move} from './attach.ts';
import {arrived, letGo, typedInto, type Held} from './holding.ts';
import {keyFor, spoken} from './keys.ts';
import {loadTerm, loaded, type TermCode} from './loadTerm.ts';
import {PHONE_KEYS, fontFor, onlyReports, paneUrl, pasted, protocols, sizeFor, shortName, typed, type Input, type Link} from './panes.ts';
import {TERM_FONT} from './fonts.ts';
import {followFont} from './termFont.ts';
import {HOLDS_MS, paneMemory} from './paneMemory.ts';
import {answerMs, described, paneSocket, type Outcome, type Typed} from './paneSocket.ts';
import {KeptMessage, PaneComposer} from './PaneComposer.tsx';
import {PaneField, emptied} from './PaneField.tsx';
import {History, ReadBar, type Find} from './ReadBack.tsx';
import {LIGHT_THEME, LightColours} from './termColors.ts';
import {DARK_ANSI, DARK_BG} from './theme/terminal.ts';
import {attached, forgetFile, upload} from './upload.ts';

const RETRY_MS = 2000;
/** A phone's Read view asks for the output no more often than this. */
const READ_MS = 2000;
/** A phone's Read is sent whole again as output comes, so it is short: about 20 kB a time. */
const READ_LINES = 200;
/** How far a finger or a wheel goes up at the top before it reads back. */
const SCROLL_PX = 60;
/** A wheel quiet this long ends its gesture, and one that starts this soon after a key is no scroll. */
const GESTURE_MS = 300;
const TYPING_MS = 1000;
/**
 * The keys xterm does not get. The browser's: its paste, and copying a selection. And Shift+Enter
 * where the program takes a new line (#2093): xterm says a plain Enter for it, which sends.
 */
const notXterms = (term: {hasSelection: () => boolean}, newline: () => string | null, type: (text: string) => void) => (event: KeyboardEvent) => {
  if (event.key === 'Enter' && event.shiftKey && !event.ctrlKey && !event.altKey && !event.metaKey && !event.isComposing) {
    const text = newline();
    if (text) {
      // Else the browser puts its own Enter into xterm's text area.
      event.preventDefault();
      if (event.type === 'keydown') type(text);
      return false;
    }
  }
  const key = event.key.toLowerCase();
  if (event.ctrlKey && key === 'v') return false;
  return !(event.ctrlKey && key === 'c' && term.hasSelection());
};
/** Read-back text on a narrow screen: wrapped to its width, at this size. */
const WRAPPED_FONT = 13;
/** While the pane waits at a prompt, a phone's key row has its menu's keys too. */
const PROMPT_KEYS: [name: string, input: Input][] = [['1', typed('1')], ['2', typed('2')], ['3', typed('3')], ['Enter', typed('\r')]];
const FITS = 'Fitting also changes the pane’s size on the machine.';
const HELD = 'The pane has this size on the machine too, until you release it.';
/** The terminal follows the board's theme: the light one has its own colours, the dark one shows them as sent. */
// `allowProposedApi`: xterm's width tables are behind it.
const BOTH = {fontFamily: TERM_FONT, allowProposedApi: true};
const LOOKS = {dark: {...BOTH, theme: {background: DARK_BG, ...DARK_ANSI}}, light: {...BOTH, theme: LIGHT_THEME}};
type Mode = keyof typeof LOOKS;

/** The terminal's code, asked for when the first pane is shown, and again until it arrives. */
function useTermCode() {
  const [code, setCode] = useState<TermCode | null>(loaded);
  const [hasFailed, setFailed] = useState(false);
  useEffect(() => {
    if (code) return;
    let isOver = false;
    let retry: ReturnType<typeof setTimeout>;
    const ask = () =>
      loadTerm().then(
        got => !isOver && setCode(got),
        () => {
          if (isOver) return;
          setFailed(true);
          retry = setTimeout(ask, RETRY_MS);
        },
      );
    ask();
    return () => {
      isOver = true;
      clearTimeout(retry);
    };
  }, [code]);
  return {code, hasFailed};
}

/** What the live screen and History share. */
function prepare(term: Terminal, {Unicode11Addon}: TermCode) {
  // Emoji as wide as tmux and the programs count them: xterm's own table is Unicode 6.
  term.loadAddon(new Unicode11Addon());
  term.unicode.activeVersion = '11';
  // The default colours and the palette are the theme's. Set by a program (#1850: it printed the
  // answer to its own query), one would change under the other and the text would not read.
  for (const code of [4, 10, 11, 12]) term.parser.registerOscHandler(code, () => true);
}

const ARROW_ICONS: Record<string, typeof ArrowUp> = {Up: ArrowUp, Down: ArrowDown, Left: ArrowLeft, Right: ArrowRight};

const said = (link: Link) =>
  link.state === 'gone' ? `${link.why[0]?.toUpperCase()}${link.why.slice(1)}.${link.isFinal ? '' : ' Reconnecting.'}` : link.state === 'lost' ? 'Connection lost. Reconnecting.' : link.state === 'connecting' ? 'Connecting.' : null;

/**
 * A frame may be the program's own bytes. What it asks of its terminal is answered where it runs; an
 * answer from here, and a mouse or focus report, would be typed into the pane.
 */
function answerNothing({parser}: Terminal) {
  const swallow = () => true;
  for (const id of [{final: 'c'}, {prefix: '>', final: 'c'}, {prefix: '=', final: 'c'}, {final: 'n'}, {prefix: '?', final: 'n'}, {intermediates: '$', final: 'p'}, {prefix: '?', intermediates: '$', final: 'p'}, {prefix: '>', final: 'q'}]) parser.registerCsiHandler(id, swallow);
  for (const id of [{intermediates: '$', final: 'q'}, {intermediates: '+', final: 'q'}]) parser.registerDcsHandler(id, swallow);
  parser.registerCsiHandler({prefix: '?', final: 'h'}, onlyReports);
}

/** What a pane could not send as its agent was replaced, by agent: the pane of the next one says it. */
const handed = new Map<string, Typed[]>();

type Props = {
  agent: string;
  /** Its incarnation: what is typed here is for this one, and never for a later one. */
  life: string;
  token: string;
  /** The other computer it runs on (#2500): nothing here types until that computer says it takes typing. */
  remote?: string;
  /** One of several panes: who it is, its buttons and this view's in one row, and the split's frame is the only one. */
  split?: {name: ReactNode; tools: ReactNode; isFocused: boolean};
  /** Said after the buttons of the first row: who this is, where no heading says it. */
  about?: ReactNode;
  /** Between the terminal and a phone's keys. */
  below?: ReactNode;
  /** The phone's layout: Read and Screen, and Enter in the composer is a new line. */
  isPhone?: boolean;
  /** The message field: a phone's and a touch screen's always, a computer's by the fleet's setting. */
  hasField: boolean;
  isBlocked?: boolean;
  /** When that was asked for. */
  stateAt?: number;
  /** Where the composer goes on a computer: under all the panes and their question. */
  composerSlot?: HTMLElement | null;
};

export function PaneTerm({agent, life, token, remote, split, about, below, isPhone = false, hasField, isBlocked = false, stateAt = 0, composerSlot}: Props) {
  const host = useRef<HTMLDivElement>(null);
  const send = useRef<(input: Input, name?: string, settle?: (outcome: Outcome) => void) => boolean>(() => false);
  // Typed here and not confirmed by the hub: it may not have reached the pane.
  const [unsent, setUnsent] = useState<Typed[]>([]);
  const unsentNow = useRef<Typed[]>([]);
  const addUnsent = (more: Typed[]) => setUnsent((unsentNow.current = [...unsentNow.current, ...more]));
  const [link, setLink] = useState<Link>({state: 'connecting'});
  const [refused, setRefused] = useState<string | null>(null);
  const [history, setHistory] = useState<string | null>(null);
  // Said with a history: the multiplexer keeps nothing of the program above its screen (#3253).
  const [noneAbove, setNoneAbove] = useState(false);
  // The hub takes a composed message.
  const [composes, setComposes] = useState(false);
  // What a phone's person chose; before that, Read where there is a composer to type into.
  const [chosen, setChosen] = useState<'read' | 'screen' | null>(null);
  const [hasNew, setNew] = useState(false);
  const [isFinding, setFinding] = useState(false);
  const find = useRef<Find | null>(null);
  const [size, setSize] = useState({cols: 80, rows: 24, fontSize: 12});
  const [isFocused, setFocused] = useState(false);
  const [isFitted, setFitted] = useState(false);
  // The hub can only read this pane's screen (Orca): no history and no resize.
  const [onlyReads, setOnlyReads] = useState(false);
  const isRemote = remote !== undefined;
  // An app's terminal on this machine that the hub only reads (#804): `reads` and `answers`, and no
  // `composes`. Decided at a socket's first frame, as `composes` comes after `answers`.
  const [isAppOnly, setAppOnly] = useState(false);
  // Another computer's pane that takes typing: said on a socket before its first frame, or never.
  const [typesThere, setTypesThere] = useState(false);
  /** Nothing here types. */
  const isShut = (isRemote && !typesThere) || isAppOnly;
  // For what hears a key, a paste or a socket.
  const shut = useRef(isShut);
  shut.current = isShut;
  /** What the hub says of typing on that computer. */
  const [notTyped, setNotTyped] = useState<string | null>(null);
  const noBox = useRef<HTMLDivElement>(null);
  /** Raised by "Try again" after a final end: a new terminal and socket. */
  const [tries, setTries] = useState(0);
  // Somebody has it scrolled back in herdr, so the screen shown is an old one.
  const [isScrolledBack, setScrolledBack] = useState(false);
  // This pane's own files on their way: up to three terminals are drawn at once.
  const [files, setFiles] = useState<Attached[]>([]);
  const waiting = useRef<Attached[]>([]);
  const isDrawn = useRef(true);
  const isNarrow = useMediaQuery('(max-width: 640px)');
  const isTouch = useMediaQuery('(any-pointer: coarse)');
  // Android's keyboards type through a field of the board's, not xterm's.
  const isAndroid = isTouch && /Android/.test(navigator.userAgent);
  const field = useRef<HTMLInputElement>(null);
  const mode: Mode = useTheme().mode === 'light' ? 'light' : 'dark';
  const {code, hasFailed} = useTermCode();
  // Read is for a hub with a composer, which is what a phone types into there.
  const hasViews = isPhone && composes && !onlyReads && !isRemote;
  const isRead = hasViews && (chosen ?? 'read') === 'read';
  const isBack = !isRead && history !== null;
  const isShowingHistory = history !== null;
  // For what the socket's own effect hears.
  const reading = useRef({isRead, isBack, onlyReads});
  reading.current = {isRead, isBack, onlyReads};
  /** Asks for the output: at once, or for a phone's Read as soon as its turn comes. */
  const refresh = useRef<() => void>(() => {});
  const jump = useRef<() => void>(() => {});
  const cancel = useRef<() => void>(() => {});
  const into = useRef<(input: Input) => void>(() => {});
  /** What the hub says Shift+Enter types for this pane's program. */
  const newline = useRef<string | null>(null);
  // The same function for the pane's life: what is read back is drawn anew when it changes.
  const [keys] = useState(() => (term: {hasSelection: () => boolean}) => notXterms(term, () => newline.current, text => into.current(typed(text))));

  const show = (next: Attached[]) => {
    waiting.current = next;
    if (isDrawn.current) setFiles(next);
  };
  const remove = (file: Attached) => {
    forgetFile(file.key);
    show(waiting.current.filter(f => f.key !== file.key));
  };
  // An Enter that waits for a file (#2093). In a ref, as the socket and the uploads read it.
  const held = useRef<Held>(null);
  const [isHeld, setHeld] = useState(false);
  const linkNow = useRef<Link['state']>('connecting');
  // Of the pane, not of its socket: the terminal is made anew when the theme changes.
  const [memory] = useState(paneMemory);
  /** Since when there is no live socket, and what then ends the wait of a held Enter. */
  const cutAt = useRef<number | null>(null);
  const cutEnds = useRef<ReturnType<typeof setTimeout>>(undefined);
  const toast = useToast();
  const keep = (next: Held) => {
    held.current = next;
    if (isDrawn.current) setHeld(!!next);
  };
  const uploading = () => waiting.current.filter(f => f.phase === 'uploading').map(f => f.key);
  /** What is typed into the terminal. `false`: nothing was sent. */
  const typeIn = (input: Input) => {
    const next = typedInto(held.current, input, uploading());
    // Over a socket that is not there and with no memory, nothing waits: it is said as unsent.
    if (next.held && linkNow.current !== 'live' && !memory.isTaking()) return send.current(input);
    keep(next.held);
    return next.send.map(one => send.current(one)).every(Boolean);
  };
  const release = () => {
    const rest = letGo(held.current);
    keep(null);
    rest.forEach(input => send.current(input));
  };
  const notEntered = (why: string) => {
    release();
    toast({body: `Enter was not sent: ${why}.`, type: 'error', isAutoHide: false});
  };
  /** Nothing held is sent later. */
  const lose = () => {
    const lost = held.current?.queue;
    if (!lost) return;
    keep(null);
    // What is typed next would go without it.
    if (linkNow.current !== 'live') memory.shut();
    addUnsent(lost.map(input => ({input})));
  };
  const discard = (file: Attached) => {
    if (held.current?.waits.includes(file.key)) release();
    remove(file);
  };
  /** A file that is uploaded has its path typed: `false` with no socket to type it into. */
  const enter = ({key, file, label}: Attached) => {
    const input: Input = {type: 'file', file: file!};
    if (!held.current) return send.current(input, label);
    // Added since the Enter: it waits behind it like what is typed.
    if (!held.current.waits.includes(key)) return typeIn(input);
    // The Enter goes once the hub says the path is in.
    return send.current(input, label, outcome => {
      if (!isDrawn.current) return;
      if (outcome.how === 'refused') return notEntered(`${label} was not typed: ${outcome.why}`);
      if (outcome.how === 'unconfirmed') {
        addUnsent([{input, name: label}]);
        return lose();
      }
      const next = arrived(held.current, key, uploading());
      keep(next.held);
      next.send.forEach(one => send.current(one));
    });
  };
  // Uploaded, its path is pasted and its chip goes; a removed one, or one of a pane left, is not.
  const move = (key: string) => (change: Move) => {
    const file = waiting.current.find(f => f.key === key);
    if (!file || !isDrawn.current) return;
    const next = moved(file, change);
    if (next.phase === 'done' && enter(next)) return remove(next);
    const failed = next.phase === 'done' ? moved(file, {do: 'fail', error: 'the terminal is not connected'}) : next;
    show(waiting.current.map(f => (f.key === key ? failed : f)));
    if (failed.phase === 'failed' && held.current?.waits.includes(key)) notEntered(`${failed.label} was not uploaded`);
  };
  const add = (some: File[]) => {
    for (const file of some) {
      const entry = attached(file, []);
      show([...waiting.current, entry]);
      upload(entry, move(entry.key));
    }
  };
  const addNow = useRef(add);
  addNow.current = add;
  const box = useRef<HTMLDivElement>(null);
  // Files go to the hub's machine: none for another computer's pane, typed into or not.
  useDropTarget(isRemote || isAppOnly ? noBox : box, add);
  useFailedFiles(files, remove);
  useEffect(() => {
    isDrawn.current = true;
    return () => {
      isDrawn.current = false;
      const left = held.current?.queue;
      held.current = null;
      // The pane is gone, so it is said over whatever is shown instead.
      if (left) setTimeout(() => toast({body: `Not sent to ${shortName(agent)}, left while a file was uploading: ${described(left.map(input => ({input})))}`, type: 'error', isAutoHide: false}));
      waiting.current.forEach(file => forgetFile(file.key));
    };
  }, []);

  useEffect(() => {
    const typed = handed.get(agent);
    if (!typed) return;
    handed.delete(agent);
    addUnsent(typed);
  }, []);

  // The terminal is made anew under the one who types, as when the system turns dark: the new one
  // takes the keys, else the letters typed on work the page's shortcuts (#2719).
  const hadKeys = useRef(false);

  useEffect(() => {
    if (!code) return;
    const term = new code.Terminal({...LOOKS[mode], cols: 80, rows: 24, fontSize: 12, scrollback: 0, cursorBlink: false, disableStdin: isRemote});
    const colours = mode === 'light' ? new LightColours() : null;
    prepare(term, code);
    term.open(host.current!);
    if (hadKeys.current) term.focus();
    // Once there is a box to fit into: the first frame may be drawn before the font comes.
    let isFramed = false;
    const unfollow = followFont(term, () => isFramed && fit());
    answerNothing(term);
    // A keyboard of its own still types here; the on-screen one stays down.
    if (isAndroid || isRemote) term.textarea!.readOnly = true;
    // A view lower than the terminal keeps the cursor's row, the agent's input line, in sight. It moves
    // only when the cursor or a size does, so a scroll by hand stays where it was put.
    let row = -1;
    const follow = () => {
      const view = box.current;
      // Gone: a frame was still to come when the pane closed. No height: History is shown in its place.
      const line = (host.current?.offsetHeight ?? 0) / term.rows;
      if (!view || !line) return;
      row = term.buffer.active.cursorY;
      // Two rows under it too, where a program draws its status.
      view.scrollTop = Math.min(row * line, (row + 3) * line + 8 - view.clientHeight);
    };
    const moved = () => term.buffer.active.cursorY !== row && follow();
    const fit = () => {
      // Gone, as in `follow`.
      if (!box.current) return;
      const {clientWidth: width, clientHeight: height} = box.current;
      const fontSize = fontFor({width, height}, term.cols, term.rows);
      term.options.fontSize = fontSize;
      setSize({cols: term.cols, rows: term.rows, fontSize});
      // At the smallest font a pane can be taller than its box.
      requestAnimationFrame(follow);
    };
    // A new socket's first frame draws a new screen.
    let isNew = false;
    let askedAt = 0;
    let saidComposes = false;
    let saidReads = false;
    let saidAnswers = false;
    let saidTypes = false;
    const shutTo = (is: boolean) => {
      shut.current = is;
      term.options.disableStdin = is;
      // A keyboard of its own still types on Android's; the on-screen one stays down.
      term.textarea!.readOnly = is || isAndroid;
      setAppOnly(is && !isRemote);
    };
    let turn: ReturnType<typeof setTimeout> | undefined;
    // A read-back was asked for and not left: without it, and out of Read, a history that comes is
    // Read's own, on its way as it was left. Not a count of what was asked: a refusal answers none.
    let isWanted = false;
    const ask = () => {
      turn = undefined;
      // Nobody sees it, and it is asked again on the way back.
      if (document.visibilityState === 'hidden') return;
      askedAt = Date.now();
      const {isRead} = reading.current;
      if (!isRead) isWanted = true;
      socket.send({type: 'history', ...(isRead && {lines: READ_LINES})});
    };
    // A view left takes its next turn with it.
    cancel.current = () => {
      clearTimeout(turn);
      turn = undefined;
      isWanted = false;
    };
    refresh.current = () => void (turn ??= setTimeout(ask, Math.max(0, askedAt + READ_MS - Date.now())));
    jump.current = () => {
      cancel.current();
      setHistory(null);
      setNew(false);
      setFinding(false);
      term.focus();
    };
    const socket = paneSocket({
      open: () => new WebSocket(paneUrl(location, agent, life), protocols(token)),
      answerMs: answerMs(location.hostname),
      isFar: isRemote,
      isHidden: () => document.visibilityState === 'hidden',
      onLink: next => {
        setLink(next);
        linkNow.current = next.state;
        clearTimeout(cutEnds.current);
        const cut = cutAt.current ?? Date.now();
        const isLate = Date.now() - cut >= HOLDS_MS;
        cutAt.current = next.state === 'live' ? null : cut;
        // A held Enter waits over a cut as long as what is typed does.
        if (isLate || (next.state !== 'live' && !memory.isTaking())) lose();
        if (next.state === 'live') return;
        cutEnds.current = setTimeout(lose, Math.max(0, cut + HOLDS_MS - Date.now()));
        // The next hub says for itself.
        if (next.state === 'connecting') newline.current = null;
        if (next.state === 'connecting') setScrolledBack(false);
        isNew = true;
        if (next.state === 'connecting') saidComposes = saidReads = saidAnswers = saidTypes = false;
        // The hub releases a held size with its socket.
        setFitted(false);
      },
      onHeard: message => {
        if (message.type === 'frame') {
          const isResized = message.cols !== term.cols || message.rows !== term.rows;
          if (isResized) term.resize(message.cols, message.rows);
          if (isResized || isNew) {
            // The next hub says for itself, before its first screen: one rolled back has no composer.
            if (isNew) {
              setComposes(saidComposes);
              setOnlyReads(saidReads);
              setTypesThere(saidTypes);
              shutTo(isRemote ? !saidTypes : saidReads && saidAnswers && !saidComposes);
            }
            isNew = false;
            // xterm 6 without scrollback can keep the screen scrolled by one row over a resize. The
            // reset is queued like a write, so it follows what is still unwritten; the frame redraws.
            term.write('\x1bc');
            colours?.reset();
            isFramed = true;
            fit();
          }
          term.write(colours ? colours.write(message.bytes) : message.bytes, moved);
          if (reading.current.isRead) refresh.current();
          else if (reading.current.isBack) setNew(true);
        } else if (message.type === 'reads') {
          saidReads = true;
          setOnlyReads(true);
        } else if (message.type === 'answers') saidAnswers = true;
        else if (message.type === 'scrolled') setScrolledBack(message.isBack);
        else if (message.type === 'newline') newline.current = message.text;
        else if (message.type === 'composes') {
          saidComposes = true;
          setComposes(true);
        }
        else if (message.type === 'history') {
          // Read was left while this was on its way: it is not a read-back somebody opened.
          if (!reading.current.isRead && !isWanted) return;
          const view = box.current!;
          // Read further up, the view stays as it is and says there is more.
          if (reading.current.isRead && view.querySelector('[data-read]') && view.scrollHeight - view.scrollTop - view.clientHeight > 8) return setNew(true);
          setNew(false);
          setHistory(message.text);
          setNoneAbove(message.noneAbove);
        }
        else if (message.type === 'fit') setFitted(message.on);
        else if (message.type === 'machine') {
          setNotTyped(message.why);
          // A socket's first word is that nothing is typed, and waits for its first frame; one that
          // takes it back shuts at once.
          if (!message.isTyping && !saidTypes) return;
          saidTypes = message.isTyping;
          setTypesThere(saidTypes);
          shutTo(!saidTypes);
          if (saidTypes) return;
          setComposes((saidComposes = false));
          newline.current = null;
        }
        else if (message.type === 'refused') setRefused(message.why);
      },
      onUnsent: more => {
        addUnsent(more);
        // Given up while the line is away: the Enter held behind it goes no more.
        if (linkNow.current !== 'live') lose();
      },
      memory,
    });
    send.current = (input, name, settle) => {
      if (shut.current) return false;
      // Another computer's pane takes nothing from the moment its line is cut until a new socket has
      // said that it takes typing, and drawn, unless that computer remembers what a page typed.
      if (isRemote && linkNow.current !== 'live' && !memory.isKeeping()) return false;
      const isSent = socket.send(input, name, settle);
      if (isSent) setRefused(null);
      return isSent;
    };
    const seen = () => {
      if (document.visibilityState === 'hidden') return socket.hide();
      socket.wake();
      if (reading.current.isRead) refresh.current();
    };
    document.addEventListener('visibilitychange', seen);
    window.addEventListener('pageshow', seen);
    window.addEventListener('online', seen);
    let typedAt = 0;
    // What is typed or pasted here or into what is read back: the live screen comes back for it.
    into.current = input => {
      typedAt = Date.now();
      if (reading.current.isBack) jump.current();
      typeIn(input);
    };
    term.onData(data => into.current(typed(data)));
    term.attachCustomKeyEventHandler(keys(term));
    const paste = (event: ClipboardEvent) => {
      // Left to xterm, which takes nothing where nothing is typed.
      if (shut.current) return;
      event.preventDefault();
      event.stopPropagation();
      // A copied file or screenshot; a copied text has none.
      const copied = [...(event.clipboardData?.files ?? [])];
      if (copied.length) return void (isRemote || addNow.current(copied));
      const text = event.clipboardData?.getData('text/plain');
      if (text) into.current(pasted(text));
    };
    const element = host.current!;
    // Scrolling up at the top of the live screen reads back.
    const view = box.current!;
    view.addEventListener('paste', paste, true);
    const atTop = () => {
      const {isRead, isBack, onlyReads} = reading.current;
      return !isRemote && !isRead && !isBack && !onlyReads && view.scrollTop <= 0;
    };
    const up = (event: Event) => {
      if (!atTop()) return;
      event.preventDefault();
      event.stopPropagation();
      refresh.current();
    };
    let from = 0;
    // A wheel asks for as much of a scroll as a finger, in one gesture and not amid typing: a
    // touchpad brushed while writing opens nothing.
    let turned = 0;
    let turnedAt = 0;
    let isAccident = false;
    const wheel = (event: WheelEvent) => {
      if (event.ctrlKey) return;
      const now = Date.now();
      if (now - turnedAt > GESTURE_MS) {
        turned = 0;
        isAccident = now - typedAt < TYPING_MS;
      }
      turnedAt = now;
      // In pixels, or in lines of about that height.
      turned = atTop() && event.deltaY < 0 ? turned - event.deltaY * (event.deltaMode ? 20 : 1) : 0;
      if (!isAccident && turned >= SCROLL_PX) up(event);
    };
    const touch = (event: TouchEvent) => void (from = event.touches[0].clientY);
    const drag = (event: TouchEvent) => event.touches.length === 1 && event.touches[0].clientY - from > SCROLL_PX && up(event);
    element.addEventListener('wheel', wheel, {capture: true, passive: false});
    element.addEventListener('touchstart', touch, {capture: true, passive: true});
    element.addEventListener('touchmove', drag, {capture: true, passive: false});
    const watch = new ResizeObserver(fit);
    watch.observe(box.current!);
    return () => {
      document.removeEventListener('visibilitychange', seen);
      window.removeEventListener('pageshow', seen);
      window.removeEventListener('online', seen);
      watch.disconnect();
      view.removeEventListener('paste', paste, true);
      element.removeEventListener('wheel', wheel, true);
      element.removeEventListener('touchstart', touch, true);
      element.removeEventListener('touchmove', drag, true);
      clearTimeout(turn);
      clearTimeout(cutEnds.current);
      socket.close(isDrawn.current);
      if (!isDrawn.current && unsentNow.current.length) {
        // For one drawn in the same step alone: a pane opened later is not told.
        const typed = unsentNow.current;
        handed.set(agent, typed);
        setTimeout(() => handed.get(agent) === typed && handed.delete(agent));
      }
      unfollow();
      hadKeys.current = !!host.current?.contains(document.activeElement);
      term.dispose();
    };
  }, [code, agent, life, token, mode, isAndroid, isRemote, tries]);

  // A phone's Read comes up with the output; leaving it leaves none of it behind.
  useEffect(() => {
    if (isRead && link.state === 'live') refresh.current();
  }, [isRead, link.state]);
  const view = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const pane = view.current!;
    const toggle = () => (reading.current.isBack ? jump.current() : refresh.current());
    pane.addEventListener('toggle-read', toggle);
    return () => pane.removeEventListener('toggle-read', toggle);
  }, []);
  // Mod+F finds in what is read back, not in the page around it.
  const isMine = !split || split.isFocused;
  useEffect(() => {
    if (!isBack || !isMine) return;
    const isMac = /Mac|iPhone|iPad/.test(navigator.platform);
    const onKey = (event: KeyboardEvent) => {
      if (event.code !== 'KeyF' || event.altKey || event.shiftKey || !(isMac ? event.metaKey : event.ctrlKey) || document.querySelector('dialog[open]')) return;
      event.preventDefault();
      event.stopPropagation();
      setFinding(true);
    };
    window.addEventListener('keydown', onKey, true);
    return () => window.removeEventListener('keydown', onKey, true);
  }, [isBack, isMine]);

  const pick = (one: 'read' | 'screen') => {
    cancel.current();
    setChosen(one);
    setHistory(null);
    setNew(false);
  };

  const note = !code && hasFailed ? 'The terminal did not load. Reload the page if this stays.' : said(link);
  const fit = () => {
    const {clientWidth: width, clientHeight: height} = box.current!;
    // Less the box's padding, on both sides.
    send.current(isFitted ? {type: 'release'} : {type: 'fit', ...sizeFor({width: width - 8, height: height - 8})});
  };
  // Narrow, what is read back wraps to the screen; else it keeps the pane's columns.
  const wrapped = isNarrow && box.current ? {cols: Math.max(20, Math.floor((box.current.clientWidth - 8) / (WRAPPED_FONT * 0.61))), fontSize: WRAPPED_FONT} : size;
  const composer = composes && isMine && hasField && (
    <PaneComposer agent={agent} hasNoFiles={isRemote} isPhone={isPhone} isTouch={isTouch} isLive={link.state === 'live'} isBlocked={isBlocked} stateAt={stateAt} send={(input, settle) => send.current(input, undefined, settle)} />
  );
  return (
    <VStack gap={1} height="100%" ref={view} data-pane-view="" {...(!onlyReads && !isRemote && {'data-can-read': ''})}>
      {isRemote && <Text type="supporting" data-remote="">{`On ${remote}, another computer. ${typesThere ? 'Typing goes there.' : `Read only. ${notTyped ?? ''}`}`}</Text>}
      {isAppOnly && <Text type="supporting">Only to read here: type in the app</Text>}
      <HStack gap={split ? 1 : 2} vAlign="center" wrap={split ? 'nowrap' : 'wrap'}>
        {split?.name}
        {/* Before the words: they change as focus leaves the terminal, and a button after them would move from under the pointer. */}
        {isRemote ? null : onlyReads ? (
          <Text type="supporting" color="secondary" maxLines={split ? 1 : 0}>The screen is read about once a second. No colors, cursor, history or resize.</Text>
        ) : hasViews ? (
          /* The library says nothing to `onChange` for the chosen one, and a second press reads again. */
          <SegmentedControl label="View" size="sm" value={isRead ? 'read' : 'screen'} onChange={pick as (one: string) => void}>
            <SegmentedControlItem value="read" label="Read" onClick={() => isRead && refresh.current()} />
            <SegmentedControlItem value="screen" label="Screen" onClick={() => isRead || pick('screen')} />
          </SegmentedControl>
        ) : (
          !isBack && <Button size="sm" variant="ghost" label="History" onMouseDown={event => event.preventDefault()} {...(split && {icon: <HistoryIcon size={16} />, isIconOnly: true, tooltip: 'History'})} isDisabled={link.state !== 'live'} onClick={() => refresh.current()} />
        )}
        {/* In a split it is offered in the focused pane, its warning in the tooltip; a held size keeps its release. */}
        {!onlyReads && !isRemote && (!split || split.isFocused || isFitted) && (
          <Button
            size="sm"
            variant={isFitted ? 'primary' : 'secondary'}
            label={isFitted ? 'Release size' : 'Fit to this screen'}
            {...(split && {icon: <Scaling size={16} />, isIconOnly: true, tooltip: isFitted ? `Release size. ${HELD}` : `Fit to this screen. ${FITS}`})}
            isDisabled={link.state !== 'live'}
            onClick={fit}
          />
        )}
        {!isShut && !isRemote && <PlusMenu add={add} isDisabled={link.state !== 'live'} />}
        {about}
        {/* A phone and a split have no room for the hint; the socket's state still shows. */}
        {((!isNarrow && !split && !isShut) || note || (isShut && isFocused)) && (
          <Text type="supporting" color="secondary" maxLines={split ? 1 : 0}>
            {!isNarrow && !split && !onlyReads && !isShut && !isRemote && `${isFitted ? HELD : FITS} `}
            {!code && hasFailed && <Button size="sm" label="Reload" onClick={() => location.reload()} />}
            {link.state === 'gone' && link.isFinal && <Button size="sm" label="Try again" style={{marginInlineEnd: 8}} onClick={() => setTries(n => n + 1)} />}
            {note ?? (isShut ? `${spoken(keyFor('leave')!.press[0])} leaves it.` : isFocused ? `Typing goes to this pane. ${spoken(keyFor('leave')!.press[0])} leaves it.` : `Watching. ${isAndroid ? 'Type in the field below the terminal.' : 'Click the terminal to type.'}`)}
          </Text>
        )}
        {split && (
          <StackItem size="fill">
            <HStack gap={1} hAlign="end">
              {split.tools}
            </HStack>
          </StackItem>
        )}
      </HStack>
      {isScrolledBack && <Text type="supporting" role="status">Scrolled back in Herdr. Typing goes to the end.</Text>}
      {refused && <Text type="supporting">{`Not typed: ${refused}.`}</Text>}
      {unsent.length > 0 && (
        <HStack gap={2} vAlign="center" data-unsent role="status">
          <StackItem size="fill">
            {/* It may have arrived: a lost confirmation looks the same as lost input. */}
            <Text type="supporting" style={{overflowWrap: 'anywhere'}}>{`Not confirmed as sent: ${described(unsent)}. Check the pane before you type it again.`}</Text>
          </StackItem>
          <Button size="sm" variant="ghost" label="Dismiss" style={{flexShrink: 0}} onClick={() => setUnsent((unsentNow.current = []))} />
        </HStack>
      )}
      {!hasField && !isShut && <KeptMessage agent={agent} hasNoFiles={isRemote} isLive={link.state === 'live'} send={(input, settle) => send.current(input, undefined, settle)} />}
      {isBack && (
        <ReadBar
          find={find}
          isFinding={isFinding}
          setFinding={next => {
            setFinding(next);
            if (!next) document.querySelector<HTMLElement>(`[data-pane="${agent}"] textarea`)?.focus();
          }}
          onLive={() => jump.current()}
        />
      )}
      {isShowingHistory && noneAbove && (
        <Text type="supporting" role="status" data-none-above="">
          {/* Read stays open, and a young pane has nothing above either: there, one line. */}
          Nothing is kept above this screen.{!isRead && ' A program that draws the whole screen itself, as Claude Code’s fullscreen renderer does, keeps its earlier text to itself.'}
        </Text>
      )}
      {files.some(f => f.phase !== 'failed') && <Tiles files={files.filter(f => f.phase !== 'failed')} onRemove={discard} />}
      {isHeld && (
        <Text type="supporting" color="secondary" role="status" data-held-enter="">
          Enter goes once the file is in. Esc or Ctrl+C takes it back.
        </Text>
      )}
      <div
        ref={box}
        onFocus={() => setFocused(true)}
        onBlur={() => setFocused(false)}
        style={{flex: 1, minHeight: 0, overflow: 'auto', background: LOOKS[mode].theme.background, padding: 4, outline: isFocused && !split ? '2px solid var(--color-accent)' : 'none', opacity: note ? 0.5 : 1}}>
        {/* Out of sight and not gone while the output is read: it keeps the focus, so a key typed
            then is the pane's and never one of the board's. */}
        <div ref={host} data-pane={agent} style={isShowingHistory ? {height: 0, overflow: 'hidden'} : undefined} />
        {code && history !== null && <History code={code} text={history} {...wrapped} look={LOOKS[mode]} isLight={mode === 'light'} prepare={prepare} find={find} onType={input => into.current(input)} keys={keys} quiet={answerNothing} />}
      </div>
      {hasNew && isShowingHistory && (
        <HStack hAlign="center">
          <Button
            size="sm"
            variant="primary"
            label="New output"
            onClick={() => {
              if (!isRead) return jump.current();
              box.current!.scrollTop = box.current!.scrollHeight;
              setNew(false);
              refresh.current();
            }}
          />
        </HStack>
      )}
      {below}
      {composer && (composerSlot ? createPortal(composer, composerSlot) : composer)}
      {isAndroid && !isShut && !isRead && history === null && <PaneField ref={field} send={typeIn} />}
      {isTouch && !isShut && !isBack && (
        // No press takes the focus from the terminal, so the on-screen keyboard stays open.
        <HStack gap={1} wrap="wrap" onMouseDown={event => event.preventDefault()}>
          {[...(composes && isBlocked ? PROMPT_KEYS : []), ...PHONE_KEYS].map(([name, input]) => {
            const Icon = ARROW_ICONS[name];
            return (
              <Button
                key={name}
                size="sm"
                label={name}
                icon={Icon && <Icon size={16} />}
                isIconOnly={!!Icon}
                isDisabled={link.state !== 'live'}
                style={{height: 44, minWidth: 44, paddingInline: 6}}
                onClick={() => {
                  if (typeIn(input) && field.current) emptied(field.current);
                }}
              />
            );
          })}
        </HStack>
      )}
    </VStack>
  );
}
