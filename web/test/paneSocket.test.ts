// A pane's socket over its life (#1855), with a fake socket and a fake clock.
import assert from 'node:assert/strict';
import {afterEach, beforeEach, mock, test} from 'node:test';
import {answerMs, described, paneSocket, type Typed, type Wire} from '../src/paneSocket.ts';
import type {Heard, Link} from '../src/panes.ts';

const T = 1500;
type Said = {type: string; n?: number; text?: string};
type Fake = Wire & {at: number; said: Said[]; isClosed: boolean; hub: (message: object) => void; end: () => void};

const frame = {type: 'terminal.frame', width: 80, height: 24, bytes: ''};

function view(isHidden = () => false, isFar = false) {
  const sockets: Fake[] = [];
  const unsent: Typed[] = [];
  const links: Link['state'][] = [];
  const heard: Heard[] = [];
  const socket = paneSocket({
    open: () => {
      const made: Fake = {
        at: Date.now(),
        said: [],
        isClosed: false,
        onmessage: null,
        onclose: null,
        send: data => void made.said.push(JSON.parse(data)),
        close: () => void (made.isClosed = true),
        hub: message => made.onmessage?.call(null!, {data: JSON.stringify(message)} as MessageEvent),
        end: () => made.onclose?.call(null!, null!),
      };
      sockets.push(made);
      return made;
    },
    answerMs: T,
    isFar,
    isHidden,
    onLink: link => links.push(link.state),
    onHeard: message => heard.push(message),
    onUnsent: more => unsent.push(...more),
  });
  const last = () => sockets.at(-1)!;
  /** The hub of this build takes the socket. */
  const up = () => {
    last().hub({type: 'answers'});
    last().hub(frame);
  };
  return {socket, sockets, last, up, unsent, links, heard, said: () => last().said};
}

beforeEach(() => mock.timers.enable({apis: ['setTimeout', 'Date']}));
const pass = (ms: number) => mock.timers.tick(ms);
afterEach(() => mock.timers.reset());

const text = (text: string) => ({type: 'text', text}) as const;

test('the hub’s own pane types before its first beat, and what is sent later says the newest one', () => {
  const {socket, last, up, said} = view();
  up();
  assert.equal(socket.send(text('a')), true);
  last().hub({type: 'beat', at: 100});
  socket.send(text('b'));
  // What the page lets go later, a file’s path or a held Enter, is stamped as it goes.
  last().hub({type: 'beat', at: 200});
  socket.send({type: 'file', file: 'f'});
  assert.deepEqual(said().map(m => (m as {beat?: number}).beat), [undefined, 100, 200]);
});

test('another computer’s pane types nothing before its first beat, and a key says the beat it was pressed at', () => {
  const {socket, last, up, said, unsent} = view(undefined, true);
  up();
  assert.equal(socket.send(text('a')), false);
  assert.equal(unsent.length, 1);
  assert.deepEqual(said(), []);
  last().hub({type: 'beat', at: 100});
  socket.send(text('b'));
  // The hub confirms nothing yet, and a later beat comes: what was sent keeps its own.
  last().hub({type: 'beat', at: 200});
  socket.send(text('c'));
  assert.deepEqual(said().map(m => [m.text, (m as {beat?: number}).beat]), [['b', 100], ['c', 200]]);
  // A new socket has none.
  last().end();
  pass(2000);
  up();
  assert.equal(socket.send(text('d')), false);
  assert.deepEqual(said(), []);
});

/** A far pane with one input under way, and a later one the hub refused as stalled. */
function stalled(first: 'message' | 'key') {
  const v = view(undefined, true);
  v.up();
  v.last().hub({type: 'beat', at: 100});
  const ends: unknown[] = [];
  v.socket.send(text('a'), undefined, first === 'message' ? end => void ends.push(end) : undefined);
  v.socket.send(text('b'));
  const [early, late] = v.said().map(m => m.n!);
  v.last().hub({type: 'refused', reason: 'stalled', n: late});
  return {...v, ends, early};
}

test('a later input refused on another computer’s pane leaves the message before it its own end', () => {
  const {ends, early, last} = stalled('message');
  assert.deepEqual(ends, []);
  last().hub({type: 'refused', reason: 'it came too late', n: early});
  assert.deepEqual(ends, [{how: 'refused', why: 'it came too late', isBlocked: false}]);
});

test('a socket that ends leaves such a message unconfirmed, and such a key unsent', () => {
  const message = stalled('message');
  message.last().end();
  assert.deepEqual(message.ends, [{how: 'unconfirmed'}]);
  const key = stalled('key');
  key.last().end();
  assert.deepEqual(key.unsent.map(t => (t.input as {text: string}).text), ['a']);
});

test('what stays pending does not end a line that answers its probes', () => {
  const {sockets, last, said} = stalled('key');
  for (let i = 0; i < 40; i++) {
    pass(T / 4);
    const probe = said().findLast(m => m.type === 'probe');
    if (probe) last().hub({type: 'probed', n: probe.n});
  }
  assert.equal(sockets.length, 1);
});

test('this computer’s pane takes keys with no beat, and says none', () => {
  const {socket, up, said} = view();
  up();
  assert.equal(socket.send(text('a')), true);
  assert.equal('beat' in said()[0], false);
});

test('a retry waits twice as long each time, at most 30 s, and a live socket starts it over', () => {
  const {sockets, last, up} = view();
  for (const wait of [2000, 4000, 8000, 16_000, 30_000, 30_000]) {
    const made = sockets.length;
    last().end();
    pass(wait - 1);
    assert.equal(sockets.length, made, `asked before ${wait} ms`);
    pass(1);
    assert.equal(sockets.length, made + 1, `not asked after ${wait} ms`);
  }
  up();
  last().end();
  pass(2000);
  assert.equal(sockets.length, 8);
});

test('retries stop while the page is hidden and start over on its return', () => {
  let isHidden = false;
  const {socket, sockets, last} = view(() => isHidden);
  last().end();
  pass(2000);
  last().end();
  isHidden = true;
  socket.hide();
  pass(600_000);
  assert.equal(sockets.length, 2);
  isHidden = false;
  socket.wake();
  assert.equal(sockets.length, 3, 'at once');
  last().end();
  pass(2000);
  assert.equal(sockets.length, 4, 'from the first wait again');
});

test('a socket that ends while the page is hidden is not retried until it is seen', () => {
  let isHidden = false;
  const {socket, sockets, last} = view(() => isHidden);
  isHidden = true;
  socket.hide();
  last().end();
  pass(600_000);
  assert.equal(sockets.length, 1);
  isHidden = false;
  socket.wake();
  assert.equal(sockets.length, 2);
});

test('on return a probe with no answer in time means a new socket, which the old one cannot touch', () => {
  const {socket, sockets, last, up, said, links, heard} = view();
  up();
  const old = last();
  socket.wake();
  assert.equal(said().at(-1)!.type, 'probe');
  pass(T - 1);
  assert.equal(sockets.length, 1);
  pass(1);
  assert.equal(sockets.length, 2);
  assert.ok(old.isClosed);
  const from = heard.length;
  old.hub(frame);
  old.hub({type: 'gone', why: 'late'});
  old.end();
  pass(T);
  assert.equal(heard.length, from);
  assert.deepEqual(links, ['connecting', 'live', 'connecting']);
  assert.equal(sockets.length, 2);
});

test('an answered probe keeps the socket', () => {
  const {socket, sockets, last, up, said} = view();
  up();
  socket.wake();
  last().hub({type: 'probed', n: said().at(-1)!.n});
  pass(60_000);
  assert.equal(sockets.length, 1);
});

test('frames on their way ahead of the answer give it its whole wait again', () => {
  const {socket, sockets, last, up} = view();
  up();
  socket.wake();
  for (let i = 0; i < 5; i++) {
    pass(T - 1);
    last().hub(frame);
  }
  assert.equal(sockets.length, 1);
});

test('input not confirmed in time on a page never hidden is asked about, then said unsent and not sent again', () => {
  const {socket, sockets, up, said, unsent} = view();
  up();
  const first = sockets[0];
  socket.send(text('a'));
  socket.send({type: 'paste', text: 'b\rc'});
  socket.send({type: 'key', key: 'up'});
  socket.send({type: 'file', file: 'x.png'}, 'n.png');
  socket.send(text('\x03'));
  pass(T / 2);
  assert.equal(said().at(-1)!.type, 'probe');
  assert.equal(sockets.length, 1);
  pass(T / 2);
  assert.equal(sockets.length, 2);
  assert.equal(described(unsent), 'a[pasted: b[Enter]c][Up][file: n.png][Ctrl+C]');
  up();
  pass(60_000);
  assert.deepEqual(said(), [], 'nothing is sent twice');
  assert.equal(first.said.filter(m => m.type === 'text').length, 2);
});

test('confirmed input is forgotten, and a probe answered keeps a slow pane’s socket', () => {
  const {socket, sockets, last, up, said, unsent} = view();
  up();
  socket.send(text('a'));
  socket.send(text('b'));
  last().hub({type: 'typed', n: said()[1].n});
  pass(60_000);
  assert.equal(said().length, 2, 'no probe for what is confirmed');
  socket.send(text('slow'));
  for (let i = 0; i < 6; i++) {
    pass(T / 2);
    last().hub({type: 'probed', n: said().at(-1)!.n});
  }
  assert.equal(sockets.length, 1);
  last().end();
  assert.equal(described(unsent), 'slow');
});

test('a refused input is said once, by the hub’s own words', () => {
  const {socket, last, up, said, unsent} = view();
  up();
  socket.send(text('a'));
  last().hub({type: 'refused', reason: 'no agent', n: said()[0].n});
  last().end();
  assert.deepEqual(unsent, []);
});

// The hub joins letters typed in a row into one write, and its refusal names the last of them.
test('a refusal covers every letter of the joined write it names', () => {
  const {socket, sockets, last, up, said, unsent} = view();
  up();
  for (const letter of 'abc') socket.send(text(letter));
  last().hub({type: 'refused', reason: 'no agent', n: said()[2].n});
  pass(60_000);
  assert.equal(said().length, 3, 'no probe');
  assert.equal(sockets.length, 1);
  last().end();
  assert.deepEqual(unsent, []);
});

const message = {type: 'send', text: 'm', files: [] as string[]} as const;

test('a composed message is told its own end: typed, refused, or not confirmed', () => {
  const {socket, last, up, said, unsent, heard} = view();
  up();
  const ends: string[] = [];
  const send = () => socket.send(message, undefined, outcome => ends.push(outcome.how));
  send();
  last().hub({type: 'typed', n: said()[0].n});
  send();
  last().hub({type: 'refused', reason: 'at a prompt', blocked: true, n: said()[1].n});
  send();
  last().end();
  assert.deepEqual(ends, ['typed', 'refused', 'unconfirmed']);
  assert.deepEqual(unsent, [], 'its own field says it');
  assert.ok(!heard.some(m => m.type === 'refused'));
});

test('a pane left a moment after a send still hears that it was typed', () => {
  const {socket, sockets, last, up, said, heard} = view();
  up();
  const ends: string[] = [];
  socket.send(message, undefined, outcome => ends.push(outcome.how));
  socket.close();
  assert.ok(!last().isClosed);
  const from = heard.length;
  last().hub(frame);
  last().hub({type: 'typed', n: said()[0].n});
  assert.deepEqual(ends, ['typed']);
  assert.equal(heard.length, from, 'a pane left draws nothing');
  assert.ok(last().isClosed);
  pass(60_000);
  assert.equal(sockets.length, 1);
});

test('a pane left with no answer in time closes and says not confirmed', () => {
  const {socket, last, up} = view();
  up();
  const ends: string[] = [];
  socket.send(message, undefined, outcome => ends.push(outcome.how));
  socket.close();
  pass(T);
  assert.deepEqual(ends, ['unconfirmed']);
  assert.ok(last().isClosed);
});

test('what is typed while the pane is not live is said unsent and kept for no later', () => {
  const {socket, last, up, said, unsent} = view();
  up();
  last().end();
  assert.equal(socket.send(text('late')), false);
  pass(2000);
  up();
  assert.deepEqual(said(), []);
  assert.equal(described(unsent), 'late');
});

// A hub of before #1855 says no `answers`: its silence says nothing.
test('with a hub that does not answer, nothing is numbered, probed or given up', () => {
  const {socket, sockets, last, said, unsent} = view();
  last().hub(frame);
  socket.send(text('a'));
  socket.wake();
  pass(600_000);
  assert.deepEqual(said(), [text('a')]);
  assert.equal(sockets.length, 1);
  last().end();
  socket.send(text('b'));
  assert.deepEqual(unsent, []);
});

test('a socket that never says a word is given up, on return at once', () => {
  const {socket, sockets} = view();
  pass(T + 1);
  socket.wake();
  assert.equal(sockets.length, 2, 'asked for before the page was away');
  pass(20_000);
  assert.ok(sockets[1].isClosed);
  pass(2000);
  assert.equal(sockets.length, 3);
});

test('a hub on this network has less time to answer than one behind a name', () => {
  for (const host of ['localhost', '127.0.0.1', '10.1.2.3', '192.168.0.4', '172.20.0.1', 'studio.local', '[::1]', '[fd00::2]']) assert.equal(answerMs(host), 1500, host);
  for (const host of ['fleet.example', '172.32.0.1', '100.64.0.1', 'studio', '10.example.com']) assert.equal(answerMs(host), 4000, host);
});

test('a long text is cut', () => assert.equal(described([{input: text('x'.repeat(500))}]).length, 161));

test('an end the hub says is final asks for no socket again, one it does not is asked for again', () => {
  const {socket, sockets, last, up} = view();
  up();
  last().hub({type: 'gone', reason: 'the connection to host attic was lost'});
  last().end();
  pass(2000);
  assert.equal(sockets.length, 2);
  last().hub({type: 'gone', reason: 'turned off there', final: true});
  last().end();
  pass(10 * 30_000);
  socket.wake();
  assert.equal(sockets.length, 2);
});
