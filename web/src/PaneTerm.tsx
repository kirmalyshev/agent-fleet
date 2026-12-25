// One pane as a terminal: xterm.js over the hub's WebSocket (#1397).
import type {Terminal} from '@xterm/xterm';
import {useEffect, useRef, useState, type ReactNode} from 'react';
import {ArrowDown, ArrowDownToLine, ArrowLeft, ArrowRight, ArrowUp, History as HistoryIcon, Scaling} from 'lucide-react';
import {Button} from '@astryxdesign/core/Button';
import {useMediaQuery} from '@astryxdesign/core/hooks';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import {useTheme} from '@astryxdesign/core/theme';
import {PlusMenu, Tiles, useDropTarget, useFailedFiles} from './Attach.tsx';
import {moved, type Attached, type Move} from './attach.ts';
import {keyFor, spoken} from './keys.ts';
import {loadTerm, loaded, type TermCode} from './loadTerm.ts';
import {PHONE_KEYS, fontFor, onlyReports, paneUrl, pasted, protocols, sizeFor, typed, type Input, type Link} from './panes.ts';
import {answerMs, described, paneSocket, type Typed} from './paneSocket.ts';
import {LIGHT_THEME, LightColours} from './termColors.ts';
import {attached, forgetFile, upload} from './upload.ts';

const RETRY_MS = 2000;
const FITS = 'Fitting also changes the pane’s size on the machine.';
const HELD = 'The pane has this size on the machine too, until you release it.';
const FONT = "'JetBrains Mono Variable', monospace";
/** The terminal follows the board's theme: the light one has its own colours, the dark one shows them as sent. */
// `allowProposedApi`: xterm's width tables are behind it.
const BOTH = {fontFamily: FONT, allowProposedApi: true};
const LOOKS = {dark: {...BOTH, theme: {background: '#16161a'}}, light: {...BOTH, theme: LIGHT_THEME}};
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
  link.state === 'gone' ? `${link.why[0]?.toUpperCase()}${link.why.slice(1)}. Reconnecting.` : link.state === 'lost' ? 'Connection lost. Reconnecting.' : link.state === 'connecting' ? 'Connecting.' : null;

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

/** The recent output, read once and scrolled here; the live screen has no scrollback of its own. */
function History({code, text, cols, rows, fontSize, mode}: {code: TermCode; text: string; cols: number; rows: number; fontSize: number; mode: Mode}) {
  const host = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const term = new code.Terminal({...LOOKS[mode], cols, rows, fontSize, scrollback: 5000, convertEol: true, disableStdin: true});
    prepare(term, code);
    term.open(host.current!);
    term.write(mode === 'light' ? new LightColours().write(text) : text, () => {
      // As tall as what it holds, so the box around it scrolls it: xterm 6 does not scroll by finger.
      term.resize(cols, term.buffer.active.length);
      const box = host.current!.parentElement!;
      box.scrollTop = box.scrollHeight;
    });
    return () => term.dispose();
  }, [code, text, cols, rows, fontSize, mode]);
  return <div ref={host} />;
}

type Props = {
  agent: string;
  token: string;
  /** One of several panes: who it is, its buttons and this view's in one row, and the split's frame is the only one. */
  split?: {name: ReactNode; tools: ReactNode; isFocused: boolean};
  /** Said after the buttons of the first row: who this is, where no heading says it. */
  about?: ReactNode;
  /** Between the terminal and a phone's keys. */
  below?: ReactNode;
};

export function PaneTerm({agent, token, split, about, below}: Props) {
  const host = useRef<HTMLDivElement>(null);
  const send = useRef<(input: Input, name?: string) => boolean>(() => false);
  // Typed here and not confirmed by the hub: it may not have reached the pane.
  const [unsent, setUnsent] = useState<Typed[]>([]);
  const [link, setLink] = useState<Link>({state: 'connecting'});
  const [refused, setRefused] = useState<string | null>(null);
  const [history, setHistory] = useState<string | null>(null);
  const [size, setSize] = useState({cols: 80, rows: 24, fontSize: 12});
  const [isFocused, setFocused] = useState(false);
  const [isFitted, setFitted] = useState(false);
  // The hub can only read this pane's screen (Orca): no history and no resize.
  const [onlyReads, setOnlyReads] = useState(false);
  // This pane's own files on their way: up to three terminals are drawn at once.
  const [files, setFiles] = useState<Attached[]>([]);
  const waiting = useRef<Attached[]>([]);
  const isDrawn = useRef(true);
  const isNarrow = useMediaQuery('(max-width: 640px)');
  const isTouch = useMediaQuery('(any-pointer: coarse)');
  const mode: Mode = useTheme().mode === 'light' ? 'light' : 'dark';
  const {code, hasFailed} = useTermCode();

  const show = (next: Attached[]) => {
    waiting.current = next;
    if (isDrawn.current) setFiles(next);
  };
  const remove = (file: Attached) => {
    forgetFile(file.key);
    show(waiting.current.filter(f => f.key !== file.key));
  };
  // Uploaded, its path is pasted and its chip goes; a removed one, or one of a pane left, is not.
  const move = (key: string) => (change: Move) => {
    const file = waiting.current.find(f => f.key === key);
    if (!file || !isDrawn.current) return;
    const next = moved(file, change);
    if (next.phase === 'done' && send.current({type: 'file', file: next.file!}, next.label)) return remove(next);
    const failed = next.phase === 'done' ? moved(file, {do: 'fail', error: 'the terminal is not connected'}) : next;
    show(waiting.current.map(f => (f.key === key ? failed : f)));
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
  useDropTarget(box, add);
  useFailedFiles(files, remove);
  useEffect(() => {
    isDrawn.current = true;
    return () => {
      isDrawn.current = false;
      waiting.current.forEach(file => forgetFile(file.key));
    };
  }, []);

  useEffect(() => setUnsent([]), [agent]);

  useEffect(() => {
    if (!code) return;
    const term = new code.Terminal({...LOOKS[mode], cols: 80, rows: 24, fontSize: 12, scrollback: 0, cursorBlink: false});
    const colours = mode === 'light' ? new LightColours() : null;
    prepare(term, code);
    term.open(host.current!);
    answerNothing(term);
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
      const {clientWidth: width, clientHeight: height} = box.current!;
      const fontSize = fontFor({width, height}, term.cols, term.rows);
      term.options.fontSize = fontSize;
      setSize({cols: term.cols, rows: term.rows, fontSize});
      // At the smallest font a pane can be taller than its box.
      requestAnimationFrame(follow);
    };
    // A new socket's first frame draws a new screen.
    let isNew = false;
    const socket = paneSocket({
      open: () => new WebSocket(paneUrl(location, agent), protocols(token)),
      answerMs: answerMs(location.hostname),
      isHidden: () => document.visibilityState === 'hidden',
      onLink: next => {
        setLink(next);
        if (next.state === 'live') return;
        isNew = true;
        // The hub releases a held size with its socket.
        setFitted(false);
      },
      onHeard: message => {
        if (message.type === 'frame') {
          const isResized = message.cols !== term.cols || message.rows !== term.rows;
          if (isResized) term.resize(message.cols, message.rows);
          if (isResized || isNew) {
            isNew = false;
            // xterm 6 without scrollback can keep the screen scrolled by one row over a resize. The
            // reset is queued like a write, so it follows what is still unwritten; the frame redraws.
            term.write('\x1bc');
            colours?.reset();
            fit();
          }
          term.write(colours ? colours.write(message.bytes) : message.bytes, moved);
        } else if (message.type === 'reads') setOnlyReads(true);
        else if (message.type === 'history') setHistory(message.text);
        else if (message.type === 'fit') setFitted(message.on);
        else if (message.type === 'refused') setRefused(message.why);
      },
      onUnsent: more => setUnsent(before => [...before, ...more]),
    });
    send.current = (input, name) => {
      const isSent = socket.send(input, name);
      if (isSent) setRefused(null);
      return isSent;
    };
    const seen = () => (document.visibilityState === 'hidden' ? socket.hide() : socket.wake());
    document.addEventListener('visibilitychange', seen);
    window.addEventListener('pageshow', seen);
    window.addEventListener('online', seen);
    term.onData(data => send.current(typed(data)));
    term.attachCustomKeyEventHandler(event => {
      const key = event.key.toLowerCase();
      // Left to the browser: its paste, and copying a selection.
      if (event.ctrlKey && key === 'v') return false;
      return !(event.ctrlKey && key === 'c' && term.hasSelection());
    });
    const paste = (event: ClipboardEvent) => {
      event.preventDefault();
      event.stopPropagation();
      // A copied file or screenshot; a copied text has none.
      const copied = [...(event.clipboardData?.files ?? [])];
      if (copied.length) return addNow.current(copied);
      const text = event.clipboardData?.getData('text/plain');
      if (text) send.current(pasted(text));
    };
    const element = host.current!;
    element.addEventListener('paste', paste, true);
    const watch = new ResizeObserver(fit);
    watch.observe(box.current!);
    return () => {
      document.removeEventListener('visibilitychange', seen);
      window.removeEventListener('pageshow', seen);
      window.removeEventListener('online', seen);
      watch.disconnect();
      element.removeEventListener('paste', paste, true);
      socket.close();
      term.dispose();
    };
  }, [code, agent, token, mode]);

  const note = !code && hasFailed ? 'The terminal did not load. Trying again; reload the page if this stays.' : said(link);
  const fit = () => {
    const {clientWidth: width, clientHeight: height} = box.current!;
    // Less the box's padding, on both sides.
    send.current(isFitted ? {type: 'release'} : {type: 'fit', ...sizeFor({width: width - 8, height: height - 8})});
  };
  return (
    <VStack gap={1} height="100%">
      <HStack gap={split ? 1 : 2} vAlign="center" wrap={split ? 'nowrap' : 'wrap'}>
        {split?.name}
        {/* Before the words: they change as focus leaves the terminal, and a button after them would move from under the pointer. */}
        {onlyReads ? (
          <Text type="supporting" color="secondary" maxLines={split ? 1 : 0}>Orca: the screen is read about once a second. No colors, cursor, history or resize.</Text>
        ) : history === null ? (
          <Button size="sm" variant="ghost" label="History" {...(split && {icon: <HistoryIcon size={16} />, isIconOnly: true, tooltip: 'History'})} isDisabled={link.state !== 'live'} onClick={() => send.current({type: 'history'})} />
        ) : (
          <Button size="sm" variant="secondary" label="Back to live" {...(split && {icon: <ArrowDownToLine size={16} />, isIconOnly: true, tooltip: 'Back to live'})} onClick={() => setHistory(null)} />
        )}
        {/* In a split it is offered in the focused pane, its warning in the tooltip; a held size keeps its release. */}
        {!onlyReads && (!split || split.isFocused || isFitted) && (
          <Button
            size="sm"
            variant={isFitted ? 'primary' : 'secondary'}
            label={isFitted ? 'Release size' : 'Fit to this screen'}
            {...(split && {icon: <Scaling size={16} />, isIconOnly: true, tooltip: isFitted ? `Release size. ${HELD}` : `Fit to this screen. ${FITS}`})}
            isDisabled={link.state !== 'live'}
            onClick={fit}
          />
        )}
        {!onlyReads && <PlusMenu add={add} isDisabled={link.state !== 'live'} />}
        {about}
        {/* A phone and a split have no room for the hint; the socket's state still shows. */}
        {((!isNarrow && !split) || note) && (
          <Text type="supporting" color="secondary" maxLines={split ? 1 : 0}>
            {!isNarrow && !split && !onlyReads && `${isFitted ? HELD : FITS} `}
            {note ?? (isFocused ? `Typing goes to this pane. ${spoken(keyFor('leave')!.press[0])} leaves it.` : 'Watching. Click the terminal to type.')}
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
      {refused && <Text type="supporting">{`Not typed: ${refused}.`}</Text>}
      {unsent.length > 0 && (
        <HStack gap={2} vAlign="center" data-unsent role="status">
          <StackItem size="fill">
            {/* It may have arrived: a lost confirmation looks the same as lost input. */}
            <Text type="supporting" style={{overflowWrap: 'anywhere'}}>{`Not confirmed as sent: ${described(unsent)}. Check the pane before you type it again.`}</Text>
          </StackItem>
          <Button size="sm" variant="ghost" label="Dismiss" style={{flexShrink: 0}} onClick={() => setUnsent([])} />
        </HStack>
      )}
      {files.some(f => f.phase !== 'failed') && <Tiles files={files.filter(f => f.phase !== 'failed')} onRemove={remove} />}
      <div
        ref={box}
        onFocus={() => setFocused(true)}
        onBlur={() => setFocused(false)}
        style={{flex: 1, minHeight: 0, overflow: 'auto', background: LOOKS[mode].theme.background, padding: 4, borderRadius: 6, outline: isFocused && !split ? '2px solid #7c8cff' : 'none', opacity: note ? 0.5 : 1}}>
        <div ref={host} data-pane={agent} style={{display: history === null ? 'block' : 'none'}} />
        {code && history !== null && <History code={code} text={history} {...size} mode={mode} />}
      </div>
      {below}
      {isTouch && history === null && (
        // No press takes the focus from the terminal, so the on-screen keyboard stays open.
        <HStack gap={1} wrap="wrap" onMouseDown={event => event.preventDefault()}>
          {PHONE_KEYS.map(([name, input]) => {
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
                onClick={() => send.current(input)}
              />
            );
          })}
        </HStack>
      )}
    </VStack>
  );
}
