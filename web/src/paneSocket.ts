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
  isHidden: () => boolean;
  onLink: (link: Link) => void;
  onHeard: (message: Heard) => void;
  /** What may not have reached the pane. It is not sent again. */
  onUnsent: (typed: Typed[]) => void;
};

const isTyping = ({type}: Input) => type === 'text' || type === 'paste' || type === 'key' || type === 'file';

export function paneSocket({open, answerMs, isHidden, onLink, onHeard, onUnsent}: Env) {
  let link: Link = {state: 'connecting'};
  /** `null` between a socket that ended and the retry. */
  let socket: Wire | null = null;
  let isOver = false;
  /** This socket's hub answers probes and confirms input. From one that does not, silence says nothing. */
  let answers = false;
  let hasAnswered = false;
  let pending: (Typed & {n: number; at: number})[] = [];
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

  /** The socket is nobody's from here: a late event of it changes nothing. */
  const drop = () => {
    clearTimeout(check);
    const old = socket;
    socket = null;
    answers = false;
    probe = null;
    old?.close();
    const lost = pending;
    pending = [];
    if (lost.length) onUnsent(lost.map(({input, name}) => ({input, name})));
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
      spoke = true;
      // The network carries: a probe on its way has its whole wait again.
      if (probe) probe.due = Date.now() + probe.wait;
      take(message);
      arm();
    };
    made.onclose = () => {
      if (made !== socket) return;
      move(closed(link));
      drop();
      later();
    };
    arm();
  };

  /** Not while the page is hidden: `wake` connects on its return. */
  const later = () => {
    clearTimeout(retry);
    if (!isHidden()) retry = setTimeout(connect, Math.min(RETRY_MS * 2 ** retries++, RETRY_MAX_MS));
  };

  const take = (message: Heard) => {
    if (message.type === 'answers') answers = hasAnswered = true;
    else if (message.type === 'probed') {
      if (message.n !== probe?.n) return;
      probe = null;
      proved = Date.now();
    } else if (message.type === 'typed') pending = pending.filter(p => p.n > message.n);
    else {
      if (message.type === 'frame') {
        retries = 0;
        onHeard(message);
        return move({state: 'live'});
      }
      // Said in the hub's own words, so none of it is unconfirmed. All up to the number: letters
      // joined into one write are refused under the last one's, and what was written was said first.
      const {type} = message;
      if (type === 'refused' && message.n !== undefined) {
        const upTo = message.n;
        pending = pending.filter(p => p.n > upTo);
      }
      if (message.type === 'gone') move({state: 'gone', why: message.why});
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
    if (!socket || isHidden()) return;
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
    send(input: Input, name?: string) {
      if (link.state !== 'live') {
        // A file that was not pasted says so on its own tile.
        if (hasAnswered && isTyping(input) && input.type !== 'file') onUnsent([{input}]);
        return false;
      }
      if (!answers || !isTyping(input)) {
        socket!.send(JSON.stringify(input));
        return true;
      }
      const n = ++count;
      pending.push({input, name, n, at: Date.now()});
      socket!.send(JSON.stringify({...input, n}));
      arm();
      return true;
    },
    /** The page is seen again, or the network is back. */
    wake() {
      if (isOver) return;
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
      drop();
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
