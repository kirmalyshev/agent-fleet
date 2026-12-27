// One pane's socket over its life (#1855): retries, the question whether it still reaches the hub,
// and what was typed into it that the hub has not confirmed. No DOM: a test drives it with a fake
// socket and a fake clock.
import {closed, heard, type Heard, type Input, type Link} from './panes.ts';

/** The first retry; each next one waits twice as long, up to `RETRY_MAX_MS`. */
export const RETRY_MS = 2000;
export const RETRY_MAX_MS = 30_000;
/** A socket that has said nothing for this long after it was asked for will not. */
export const CONNECT_MS = 20_000;

/** How long an answer may take: a hub on this network answers sooner than one behind a tunnel. */
export const answerMs = (hostname: string) =>
  /^(localhost|.+\.local|127\.[\d.]+|10\.[\d.]+|192\.168\.[\d.]+|172\.(1[6-9]|2\d|3[01])\.[\d.]+|\[(::1|f[cde][\da-f:]*)\])$/i.test(hostname) ? 1500 : 4000;

/** Where a pane's link may go. A new socket in place of one still open goes to `connecting`. */
const MOVES: Record<Link['state'], Link['state'][]> = {
  connecting: ['connecting', 'live', 'gone', 'lost'],
  live: ['connecting', 'gone', 'lost'],
  gone: ['connecting'],
  lost: ['connecting'],
};

/** What was typed, and the name of the file it was, if it was one. */
export type Typed = {input: Input; name?: string};

/** What it needs of a `WebSocket`; its `send` takes only text here. */
export type Wire = Pick<WebSocket, 'close' | 'onmessage' | 'onclose'> & {send: (data: string) => void};

type Env = {
  open: () => Wire;
  answerMs: number;
  /** The pane is on another computer: nothing is typed there before its first beat. */
  isFar?: boolean;
  isHidden: () => boolean;
  onLink: (link: Link) => void;
  onHeard: (message: Heard) => void;
  /** What may not have reached the pane. It is not sent again. */
  onUnsent: (typed: Typed[]) => void;
};

const isTyping = ({type}: Input) => type === 'text' || type === 'paste' || type === 'key' || type === 'file' || type === 'send';

/** How a composed message ended. `unconfirmed`: it may or may not have reached the pane. */
export type Outcome = {how: 'typed'} | {how: 'refused'; why: string; isBlocked: boolean} | {how: 'unconfirmed'};
type Settle = (outcome: Outcome) => void;

export function paneSocket({open, answerMs, isFar, isHidden, onLink, onHeard, onUnsent}: Env) {
  let link: Link = {state: 'connecting'};
  /** `null` between a socket that ended and the retry. */
  let socket: Wire | null = null;
  let isOver = false;
  /** This socket's hub answers probes and confirms input. From one that does not, silence says nothing. */
  let answers = false;
  let hasAnswered = false;
  /** This socket's newest beat. */
  let beat: number | null = null;
  /** One with `settle` is told of its own end, and is not in `onUnsent`. */
  let pending: (Typed & {n: number; at: number; settle?: Settle})[] = [];
  /** Closed by the page with a message still on its way: the socket stays for its answer. */
  let closing: ReturnType<typeof setTimeout> | undefined;
  let count = 0;
  let probe: {n: number; due: number; wait: number} | null = null;
  let born = 0;
  let spoke = false;
  let proved = 0;
  let retries = 0;
  let retry: ReturnType<typeof setTimeout> | undefined;
  let check: ReturnType<typeof setTimeout> | undefined;

  const move = (next: Link) => {
    if (!MOVES[link.state].includes(next.state)) return;
    onLink((link = next));
  };

  /** The hub said that waiting does not mend this end: no socket is asked for again. */
  const isEnded = () => link.state === 'gone' && !!link.isFinal;

  /** The socket is nobody's from here: a late event of it changes nothing. */
  const drop = () => {
    clearTimeout(check);
    const old = socket;
    socket = null;
    answers = false;
    beat = null;
    probe = null;
    old?.close();
    clearTimeout(closing);
    const lost = pending;
    pending = [];
    lost.forEach(p => p.settle?.({how: 'unconfirmed'}));
    const typed = lost.filter(p => !p.settle);
    if (typed.length) onUnsent(typed.map(({input, name}) => ({input, name})));
  };

  const connect = () => {
    clearTimeout(retry);
    move({state: 'connecting'});
    const made = open();
    socket = made;
    born = Date.now();
    spoke = false;
    made.onmessage = event => {
      if (made !== socket) return;
      const message = heard(event.data);
      if (!message) return;
      // Closed: only the fate of what was sent is still listened for.
      if (isOver) {
        if (message.type === 'typed' || message.type === 'refused') take(message);
        if (!pending.some(p => p.settle)) drop();
        return;
      }
      spoke = true;
      // It answers no probe: beats arrive over a line that no longer takes what is sent.
      if (message.type === 'beat') return void (beat = message.at);
      // The network carries: a probe on its way has its whole wait again.
      if (probe) probe.due = Date.now() + probe.wait;
      take(message);
      arm();
    };
    made.onclose = () => {
      if (made !== socket) return;
      if (isOver) return drop();
      move(closed(link));
      drop();
      if (!isEnded()) later();
    };
    arm();
  };

  /** Not while the page is hidden: `wake` connects on its return. */
  const later = () => {
    clearTimeout(retry);
    if (!isHidden()) retry = setTimeout(connect, Math.min(RETRY_MS * 2 ** retries++, RETRY_MAX_MS));
  };

  const take = (message: Heard) => {
    if (message.type === 'answers') {
      answers = hasAnswered = true;
      onHeard(message);
    } else if (message.type === 'probed') {
      if (message.n !== probe?.n) return;
      probe = null;
      proved = Date.now();
    } else if (message.type === 'typed') {
      const done = pending.filter(p => p.n <= message.n);
      pending = pending.filter(p => p.n > message.n);
      done.forEach(p => p.settle?.({how: 'typed'}));
    } else {
      if (message.type === 'frame') {
        retries = 0;
        onHeard(message);
        return move({state: 'live'});
      }
      // Said in the hub's own words, so none of it is unconfirmed. All up to the number: letters
      // joined into one write are refused under the last one's, and what was written was said first.
      if (message.type === 'refused' && message.n !== undefined) {
        const upTo = message.n;
        const own = pending.find(p => p.n === upTo)?.settle;
        // Not all up to it on another computer's pane: the hub itself refuses a later one as
        // `stalled` while an earlier one is still under way. That one keeps its own end.
        pending = pending.filter(p => (isFar ? p.n !== upTo : p.n > upTo));
        // The composer says it where the message is.
        if (own) return own({how: 'refused', why: message.why, isBlocked: !!message.blocked});
      }
      if (message.type === 'gone') move({state: 'gone', why: message.why, ...(message.isFinal && {isFinal: true})});
      onHeard(message);
    }
  };

  const ask = (wait: number) => {
    probe = {n: ++count, due: Date.now() + wait, wait};
    socket!.send(JSON.stringify({type: 'probe', n: probe.n}));
  };

  /** Sets the one timer to what is next waited for. */
  function arm() {
    clearTimeout(check);
    if (!socket || isOver || isHidden()) return;
    // Input unconfirmed for half the time is asked about, which leaves the answer the other half.
    const due = !spoke ? born + CONNECT_MS : probe ? probe.due : pending.length && link.state === 'live' ? Math.max(pending[0].at, proved) + answerMs / 2 : null;
    if (due !== null) check = setTimeout(expired, Math.max(0, due - Date.now()));
  }

  function expired() {
    if (!spoke) {
      move({state: 'lost'});
      drop();
      return later();
    }
    if (!probe) {
      ask(answerMs / 2);
      return arm();
    }
    drop();
    connect();
  }

  connect();
  return {
    /** `false`: the pane is not live, and nothing is kept to send later. */
    send(input: Input, name?: string, settle?: Settle) {
      // The other computer refuses what says no beat: before the first one nothing is typed.
      if (link.state !== 'live' || (isFar && beat === null && isTyping(input))) {
        // A file that was not pasted says so on its own tile, a composed message in its field.
        if (hasAnswered && isTyping(input) && input.type !== 'file' && !settle) onUnsent([{input}]);
        return false;
      }
      // As it was at the press: what waits is not stamped again.
      // The hub's own pane takes what is typed before its first beat; another computer's does not.
      const said = beat !== null && isTyping(input) ? {...input, beat} : input;
      if (!answers || !isTyping(input)) {
        socket!.send(JSON.stringify(said));
        return true;
      }
      const n = ++count;
      pending.push({input, name, settle, n, at: Date.now()});
      socket!.send(JSON.stringify({...said, n}));
      arm();
      return true;
    },
    /** The page is seen again, or the network is back. */
    wake() {
      if (isOver || isEnded()) return;
      retries = 0;
      if (!socket) return connect();
      if (link.state === 'live' && answers) ask(answerMs);
      // Asked for before the page was away, and still not there.
      else if (link.state === 'connecting' && Date.now() - born > answerMs) {
        drop();
        return connect();
      }
      arm();
    },
    hide() {
      clearTimeout(retry);
      clearTimeout(check);
      probe = null;
    },
    close() {
      isOver = true;
      clearTimeout(retry);
      clearTimeout(check);
      // A message sent a moment before the pane was left: its answer is on the way.
      if (socket && pending.some(p => p.settle)) closing = setTimeout(drop, answerMs);
      else drop();
    },
  };
}

const KEY_NAMES: Record<string, string> = {'\r': 'Enter', '\x1b': 'Esc', '\t': 'Tab', '\x7f': 'Backspace'};
const spelled = (text: string) =>
  text.replace(/[\x00-\x1f\x7f]/g, c => `[${KEY_NAMES[c] ?? `Ctrl+${String.fromCharCode(c.charCodeAt(0) + 64)}`}]`);
const SHOWN = 160;

/** What was typed, in one line for a person to read, cut at `SHOWN` characters. */
export function described(typed: Typed[]) {
  const all = typed
    .map(({input, name}) => {
      if (input.type === 'text') return spelled(input.text);
      if (input.type === 'key') return `[${input.key[0].toUpperCase()}${input.key.slice(1)}]`;
      if (input.type === 'paste') return `[pasted: ${spelled(input.text)}]`;
      return input.type === 'file' ? `[file${name ? `: ${name}` : ''}]` : '';
    })
    .join('');
  return all.length > SHOWN ? `${all.slice(0, SHOWN)}…` : all;
}
