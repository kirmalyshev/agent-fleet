// A page that keeps what is typed until it has its end (#2879), over sockets that break: against a
// machine that remembers as src/pane_writer.rs does, with a fake clock.
import assert from 'node:assert/strict';
import {afterEach, beforeEach, mock, test} from 'node:test';
import {MODES, MOST, keptTyping, paneMemory, type Memory, type Mode, type Outcome} from '../src/paneMemory.ts';
import {described, paneSocket, type Typed, type Wire} from '../src/paneSocket.ts';
import type {Heard, Input, Link} from '../src/panes.ts';

const T = 1500;
type Said = {type: string; n?: number; text?: string; beat?: number; after?: number; kept?: boolean; name?: string; sent?: number; ended?: number};
type Name = {settled: number; isGivenUp: boolean; isStopped: boolean; ends: object[]};

/** The machine the pane is on, as far as a page can tell: names, numbers, gaps. */
function machine() {
  const names = new Map<string, Name>();
  const pane: string[] = [];
  /** Numbers that end otherwise than typed, and how. */
  const fails = new Map<string, {reason: string; fate: string; blocked?: boolean}>();
  const hear = (said: Said, name: Name | null, tell: (message: object) => void) => {
    if (!name || said.type === 'probe' || said.type === 'name') return;
    if (said.type === 'heard') {
      if (!name.isStopped && said.n! >= name.settled) [name.settled, name.isGivenUp, name.ends] = [said.n!, false, []];
      return;
    }
    const n = said.n!;
    const refuse = (from: number, why: {reason: string; fate: string}) => {
      const end = {type: 'refused', from, n, ...why};
      name.settled = n;
      name.ends.push(end);
      tell(end);
    };
    if (n <= name.settled) {
      const end = name.ends.find(e => (e as {from: number}).from <= n && n <= (e as {n: number}).n);
      return tell(end ? {...end, from: n, n} : {type: 'typed', n});
    }
    if (name.isStopped || name.isGivenUp || n !== name.settled + 1) {
      const from = name.settled + 1;
      name.isGivenUp = true;
      return refuse(from, {reason: name.isStopped ? 'typing was turned off' : 'what was typed before it did not go through', fate: 'not_sent'});
    }
    const fail = fails.get(said.text!);
    if (fail) {
      name.isGivenUp = true;
      return refuse(n, fail);
    }
    pane.push(said.text ?? `[${said.type}]`);
    name.settled = n;
    tell({type: 'typed', n});
  };
  const open = (said: Said, tell: (message: object) => void, joined: (name: Name) => void) => {
    const before = names.get(said.name!);
    const name = before ?? {settled: said.sent!, isGivenUp: said.ended! < said.sent!, isStopped: false, ends: []};
    names.set(said.name!, name);
    joined(name);
    tell({type: 'named', on: true, known: !!before});
    if (before) {
      name.ends.forEach(tell);
      tell({type: 'typed', n: name.settled});
    } else if (name.isGivenUp) tell({type: 'refused', from: said.ended! + 1, n: said.sent, reason: 'the program that had it ended', fate: 'may_have_arrived'});
  };
  return {names, pane, fails, hear, open};
}

type Fake = Wire & {said: Said[]; isClosed: boolean; hub: (message: object) => void; end: () => void; name: Name | null};
const frame = {type: 'terminal.frame', width: 80, height: 24, bytes: ''};

function view({isFar = false, memory = paneMemory()}: {isFar?: boolean; memory?: Memory} = {}) {
  const pc = machine();
  const sockets: Fake[] = [];
  const unsent: Typed[] = [];
  const links: Link['state'][] = [];
  const heard: Heard[] = [];
  let isHidden = false;
  /** Whether the machine hears, and whether the page hears it. */
  const line = {takes: true, answers: true};
  const make = () =>
    paneSocket({
      open: () => {
        const made: Fake = {
          said: [],
          isClosed: false,
          name: null,
          onmessage: null,
          onclose: null,
          send: data => {
            const said = JSON.parse(data) as Said;
            made.said.push(said);
            if (!line.takes) return;
            const tell = (message: object) => void (line.answers && made.hub(message));
            if (said.type === 'name') pc.open(said, tell, name => void (made.name = name));
            else if (said.type === 'probe') tell({type: 'probed', n: said.n});
            else pc.hear(said, made.name, tell);
          },
          close: () => void (made.isClosed = true),
          hub: message => made.onmessage?.call(null!, {data: JSON.stringify(message)} as MessageEvent),
          end: () => made.onclose?.call(null!, null!),
        };
        sockets.push(made);
        return made;
      },
      answerMs: T,
      isFar,
      isHidden: () => isHidden,
      onLink: link => links.push(link.state),
      onHeard: message => heard.push(message),
      onUnsent: more => unsent.push(...more),
      memory,
    });
  let socket = make();
  const last = () => sockets.at(-1)!;
  const up = (words = ['answers', 'composes', 'remembers']) => {
    words.forEach(type => last().hub({type}));
    last().hub({type: 'beat', at: Date.now()});
    last().hub(frame);
  };
  const type = (words: string) => [...words].map(letter => socket.send(text(letter)));
  return {
    ...pc,
    socket: () => socket,
    again: () => {
      socket.close(true);
      socket = make();
    },
    hide: (is: boolean) => {
      isHidden = is;
      if (is) socket.hide();
      else socket.wake();
    },
    sockets, last, up, unsent, links, heard, line, type, memory,
    inputs: () => last().said.filter(m => m.type === 'text'),
  };
}

const text = (text: string): Input => ({type: 'text', text});
const tooMuch: Input = {type: 'paste', text: 'p'.repeat(100_001)};
/** What other tests left. */
let before = 0;
beforeEach(() => {
  before = keptTyping.count();
  mock.timers.enable({apis: ['setTimeout', 'Date'], now: 1_000_000});
});
const kept = () => keptTyping.count() - before;
const pass = (ms: number) => mock.timers.tick(ms);
afterEach(() => mock.timers.reset());

test('the table of what a page may type with lists every legal move and no other', () => {
  const legal: [Mode, Mode][] = [
    ['off', 'away'],
    ['away', 'naming'], ['away', 'shut'], ['away', 'off'], ['away', 'stopped'],
    ['naming', 'open'], ['naming', 'away'], ['naming', 'shut'], ['naming', 'off'], ['naming', 'stopped'],
    ['open', 'full'], ['open', 'away'], ['open', 'stopped'],
    ['shut', 'open'], ['shut', 'off'], ['shut', 'stopped'],
    ['full', 'open'], ['full', 'shut'], ['full', 'stopped'],
    ['stopped', 'off'],
  ];
  const all = Object.keys(MODES) as Mode[];
  for (const from of all) for (const to of all) assert.equal(MODES[from].includes(to), legal.some(([a, b]) => a === from && b === to), `${from} to ${to}`);
});

/** Each way into a state, then each word a socket can say: only a listed move is made. */
test('a word that comes in a state it does not belong to changes nothing', () => {
  const ways: Record<Mode, (m: Memory) => void> = {
    off: () => {},
    away: m => void m.remembers(),
    naming: m => (m.remembers(), void m.beat(1)),
    open: m => (m.remembers(), m.beat(1), void m.named({on: true, known: false})),
    // Refused while the name was said and not answered, and with all sent but unanswered.
    shut: m => (m.remembers(), m.beat(1), void m.press(tooMuch, undefined, undefined, false)),
    full: m => {
      (m.remembers(), m.beat(1), m.named({on: true, known: false}));
      for (let i = 0; i <= MOST; i++) m.press(text('x'), undefined, undefined, true);
    },
    stopped: m => (m.remembers(), m.beat(1), m.named({on: true, known: false}), void m.stop()),
  };
  const words: Record<string, (m: Memory) => unknown> = {
    named: m => m.named({on: true, known: false}),
    unnamed: m => m.named({on: false, known: false}),
    last: m => m.last(0),
    stop: m => m.stop(),
    cut: m => m.cut(),
    drawn: m => m.drawn(),
    typed: m => m.typed(7),
    refused: m => m.refused({type: 'refused', why: '', n: 7}),
    'all typed': m => m.typed(MOST),
    'too much': m => m.press(tooMuch, undefined, undefined, false),
    lost: m => m.shut(),
    remembers: m => m.remembers(),
    beat: m => m.beat(2),
  };
  const moves: Record<Mode, Partial<Record<keyof typeof words, Mode>>> = {
    off: {remembers: 'away'},
    away: {beat: 'naming', stop: 'stopped', 'too much': 'shut', lost: 'shut'},
    naming: {named: 'open', unnamed: 'off', last: 'away', cut: 'away', stop: 'stopped', 'too much': 'shut', lost: 'shut'},
    shut: {named: 'open', unnamed: 'off', stop: 'stopped'},
    full: {'all typed': 'open', last: 'shut', cut: 'shut', stop: 'stopped'},
    open: {last: 'away', cut: 'away', stop: 'stopped'},
    stopped: {cut: 'off'},
  };
  for (const from of Object.keys(ways) as Mode[])
    for (const [word, say] of Object.entries(words)) {
      const memory = paneMemory();
      ways[from](memory);
      assert.equal(memory.mode(), from);
      say(memory);
      assert.equal(memory.mode(), moves[from][word] ?? from, `${word} while ${from}`);
    }
});

test('a page names itself after its first beat, and what is typed before the answer goes after it', () => {
  const v = view();
  for (const type of ['answers', 'composes', 'remembers']) v.last().hub({type});
  v.last().hub(frame);
  v.type('a');
  assert.deepEqual(v.last().said, []);
  pass(40);
  v.last().hub({type: 'beat', at: 5000});
  const [name, a] = v.last().said;
  assert.deepEqual([name.type, name.sent, name.ended, name.beat, name.after], ['name', 0, 0, 5000, 0]);
  assert.ok(name.name!.length <= 64);
  // Pressed 40 ms before the first beat, on that machine's clock.
  assert.deepEqual(a, {type: 'text', text: 'a', beat: 4960, after: 0, kept: true, n: 1});
  pass(30);
  v.type('b');
  assert.deepEqual(v.last().said[2], {type: 'text', text: 'b', beat: 5000, after: 30, n: 2});
});

test('a probe takes no number of the inputs', () => {
  const v = view();
  v.up();
  v.type('a');
  v.socket().wake();
  v.type('b');
  assert.deepEqual(v.inputs().map(m => m.n), [1, 2]);
});

test('600 keys over a line that breaks at every place arrive whole, in order, once, and nothing is named', () => {
  const v = view();
  v.up();
  const want: string[] = [];
  // Each kind of break in turn: the input lost, its answer lost, both fine; closed or gone silent.
  for (let i = 0; i < 600; i++) {
    if (i % 7 === 3) [v.line.takes, v.line.answers] = [i % 2 === 0, false];
    want.push(`<${i}>`);
    assert.equal(v.socket().send(text(`<${i}>`)), true);
    pass(20);
    if (i % 7 !== 5) continue;
    if (i % 3 === 0) v.again();
    else {
      v.last().end();
      pass(250);
    }
    [v.line.takes, v.line.answers] = [true, true];
    // What is typed before the new socket is up waits too.
    if (i % 5 === 0) {
      want.push(`<${i}+>`);
      v.socket().send(text(`<${i}+>`));
    }
    v.up();
  }
  assert.ok(v.sockets.length > 80);
  assert.deepEqual(v.pane, want);
  assert.deepEqual(v.unsent, []);
  assert.deepEqual(v.heard.filter(m => m.type === 'refused'), []);
  assert.equal(kept(), 0);
});

test('sent again, an input keeps its number and its press, and says that it was kept', () => {
  const v = view();
  v.up();
  pass(10);
  v.line.takes = false;
  v.type('a');
  const [first] = v.inputs();
  v.last().end();
  pass(250);
  v.line.takes = true;
  v.up();
  assert.deepEqual(v.inputs(), [{...first, kept: true}]);
  assert.deepEqual([first.beat, first.after, first.kept], [1_000_000, 10, undefined]);
});

test('a silent socket is replaced, and what was typed into it goes into the next one', () => {
  const v = view();
  v.up();
  v.line.takes = false;
  v.type('ab');
  pass(T / 2);
  assert.equal(v.last().said.at(-1)!.type, 'probe');
  pass(T / 2);
  assert.equal(v.sockets.length, 2);
  v.line.takes = true;
  v.up();
  assert.deepEqual([v.pane, v.unsent], [['a', 'b'], []]);
});

test('the machine that took it may be a program that is gone: that one is named, and what is behind it stays out', () => {
  const v = view();
  v.up();
  v.type('a');
  v.line.answers = false;
  v.type('bc');
  v.last().end();
  v.type('d');
  v.names.clear();
  v.line.answers = true;
  pass(250);
  v.up();
  assert.deepEqual([v.last().said[0].sent, v.last().said[0].ended], [3, 1]);
  assert.equal(described(v.unsent), 'bcd');
  v.type('e');
  assert.deepEqual(v.last().said.slice(1).map(m => [m.type, m.n]), [['heard', 3], ['text', 4]]);
  // `b` and `c` were typed, as "not confirmed" allows, and not a second time.
  assert.deepEqual(v.pane, ['a', 'b', 'c', 'e']);
});

test('with everything answered, what never went goes to a program that does not know the page', () => {
  const v = view();
  v.up();
  v.type('a');
  v.last().end();
  v.type('bc');
  v.names.clear();
  pass(250);
  v.up();
  assert.deepEqual([v.pane, v.unsent], [['a', 'b', 'c'], []]);
});

test('after a last word the rest goes to the next program, with the numbers after it', () => {
  const v = view();
  v.up();
  v.type('a');
  v.line.takes = false;
  v.type('bc');
  v.last().hub({type: 'last', n: 1});
  assert.ok(v.last().isClosed);
  assert.equal(v.links.at(-1), 'lost');
  v.type('d');
  v.names.clear();
  v.line.takes = true;
  pass(250);
  v.up();
  assert.deepEqual([v.last().said[0].sent, v.last().said[0].ended], [1, 1]);
  assert.deepEqual(v.inputs().map(m => [m.text, m.n, m.kept]), [['b', 2, true], ['c', 3, true], ['d', 4, true]]);
  assert.deepEqual([v.pane, v.unsent], [['a', 'b', 'c', 'd'], []]);
});

test('a last word that says more than the page heard ends that much', () => {
  const v = view();
  v.up();
  v.line.answers = false;
  v.type('ab');
  v.last().hub({type: 'last', n: 2});
  v.names.clear();
  v.line.answers = true;
  pass(2000);
  v.up();
  assert.deepEqual([v.pane, v.unsent], [['a', 'b'], []]);
});

test('a gap is named with what is behind it, and what is typed next goes after the page said that it heard', () => {
  const v = view();
  v.up();
  v.fails.set('b', {reason: 'herdr hangs', fate: 'may_have_arrived'});
  v.line.answers = false;
  v.type('abc');
  v.last().hub({type: 'typed', n: 1});
  v.line.answers = true;
  v.last().hub({type: 'refused', from: 2, n: 2, reason: 'herdr hangs', fate: 'may_have_arrived'});
  assert.equal(described(v.unsent), 'bc');
  assert.deepEqual(v.heard.filter(m => m.type === 'refused'), [], 'nobody knows that it was not typed');
  assert.deepEqual(v.last().said.at(-1), {type: 'heard', n: 3});
  // The refusal of what was behind it comes late, and says nothing new.
  v.last().hub({type: 'refused', from: 3, n: 3, reason: 'behind', fate: 'not_sent'});
  assert.equal(described(v.unsent), 'bc');
  assert.equal(v.last().said.filter(m => m.type === 'heard').length, 1);
  v.type('d');
  assert.deepEqual(v.pane, ['a', 'd']);
});

test('a refusal with nothing behind it is said in the hub’s own words alone', () => {
  const v = view();
  v.up();
  v.fails.set('b', {reason: 'no agent', fate: 'not_sent'});
  v.type('abc');
  assert.deepEqual(v.unsent, []);
  assert.deepEqual(v.heard.flatMap(m => (m.type === 'refused' ? [m.why] : [])), ['no agent']);
  assert.deepEqual(v.pane, ['a', 'c']);
});

test('that the page heard of a gap is said again on the next socket, as the first may be lost', () => {
  const v = view();
  v.up();
  v.fails.set('b', {reason: 'no agent', fate: 'not_sent'});
  const name = [...v.names.values()][0];
  v.type('ab');
  // As if the word had not come.
  [name.isGivenUp, name.ends] = [true, [{type: 'refused', from: 2, n: 2, reason: 'no agent', fate: 'not_sent'}]];
  v.last().end();
  v.type('c');
  pass(250);
  v.up();
  assert.deepEqual([v.pane, v.unsent], [['a', 'c'], []]);
  assert.equal(v.heard.filter(m => m.type === 'refused').length, 1, 'said once');
});

test('one the hub refuses by itself leaves the ones before it their own end, and nothing goes until they have it', () => {
  const v = view({isFar: true});
  v.up();
  v.line.answers = false;
  v.type('ab');
  v.last().hub({type: 'refused', n: 2, reason: 'the line to that computer is stalled', fate: 'not_sent'});
  v.type('c');
  assert.ok(!v.last().said.some(m => m.type === 'heard'));
  assert.equal(v.inputs().length, 2);
  v.last().hub({type: 'typed', n: 1});
  assert.deepEqual(v.last().said.slice(-2).map(m => [m.type, m.n]), [['heard', 2], ['text', 3]]);
  assert.deepEqual(v.unsent, []);
});

test('another computer’s pane keeps what is typed while its line is cut', () => {
  const v = view({isFar: true});
  v.up();
  v.last().hub({type: 'gone', reason: 'the connection to host attic was lost'});
  v.last().end();
  assert.deepEqual(v.type('ab'), [true, true]);
  pass(250);
  v.last().hub({type: 'machine', host: 'attic', typing: false, why: 'not yet'});
  v.up();
  assert.deepEqual([v.pane, v.unsent], [['a', 'b'], []]);
});

test('kept for 60 s it is given up with all behind it, also over a sleep, and is never typed', () => {
  for (const sleeps of [false, true]) {
    const v = view();
    v.up();
    v.last().end();
    v.type('a');
    if (sleeps) {
      v.hide(true);
      mock.timers.setTime(Date.now() + 3_600_000);
      v.type('b');
      v.hide(false);
    } else {
      pass(59_000);
      v.type('b');
      assert.deepEqual(v.unsent, []);
      pass(1000);
    }
    assert.equal(described(v.unsent), 'ab', `sleeps: ${sleeps}`);
    v.up();
    v.type('c');
    assert.deepEqual(v.pane, ['c']);
    v.socket().close();
  }
});

test('after 60 s nothing typed behind what was given up is kept, over failed tries and a new terminal, until the line is back', () => {
  for (const between of ['nothing', 'tries', 'terminal'] as const) {
    const v = view();
    v.up();
    v.last().end();
    v.type('do not ');
    pass(60_000);
    if (between === 'tries') for (let i = 0; i < 3; i++) (v.last().end(), pass(30_000));
    if (between === 'terminal') v.again();
    assert.deepEqual(v.type('rm\r'), [false, false, false], between);
    assert.equal(described(v.unsent), 'do not rm[Enter]');
    assert.equal(keptTyping.count(), before);
    v.socket().wake();
    assert.ok(!v.last().isClosed);
    // Named on the next socket, and not answered yet.
    v.line.answers = false;
    v.up();
    assert.deepEqual(v.type('x'), [false], between);
    v.last().hub({type: 'named', on: true, known: true});
    v.line.answers = true;
    v.type('ok');
    assert.deepEqual(v.pane, ['o', 'k'], between);
    assert.equal(described(v.unsent), 'do not rm[Enter]x');
    v.socket().close();
  }
});

test('behind a paste refused as too much nothing goes; what was kept before it does', () => {
  const v = view();
  v.up();
  v.last().end();
  v.type('a');
  assert.equal(v.socket().send(tooMuch), false);
  assert.deepEqual(v.type('\r'), [false]);
  pass(250);
  v.up();
  assert.deepEqual(v.pane, ['a']);
  assert.ok(described(v.unsent).startsWith('[pasted: ppp'));
  v.type('b');
  assert.deepEqual(v.pane, ['a', 'b']);
});

test('with too much unanswered on an open line nothing is taken until all has its end', () => {
  const v = view();
  v.up();
  v.line.answers = false;
  for (let i = 0; i < MOST; i++) v.type('x');
  assert.deepEqual(v.type('no'), [false, false]);
  v.last().hub({type: 'typed', n: MOST - 1});
  assert.deepEqual(v.type('rm'), [false, false], 'one has no answer yet');
  v.last().hub({type: 'typed', n: MOST});
  v.line.answers = true;
  assert.deepEqual(v.type('k'), [true]);
  assert.equal(described(v.unsent), 'norm');
  assert.equal(v.pane.length, MOST + 1);
  // Cut while full, it stays shut.
  v.line.answers = false;
  for (let i = 0; i < MOST; i++) v.type('x');
  v.type('n');
  v.last().end();
  assert.deepEqual(v.type('r'), [false]);
  v.line.answers = true;
  pass(250);
  v.up();
  assert.deepEqual(v.type('y'), [true]);
  assert.equal(v.pane.length, 2 * MOST + 2);
});

test('while something waits the page tries after 0.25, 0.5, 1, 2 and 2 s, and else as before', () => {
  const v = view();
  v.up();
  v.last().end();
  // Set with nothing to send: the first key does not wait for it.
  pass(100);
  v.type('a');
  for (const wait of [250, 500, 1000, 2000, 2000]) {
    const made = v.sockets.length;
    pass(wait - 1);
    assert.equal(v.sockets.length, made, `before ${wait}`);
    pass(1);
    assert.equal(v.sockets.length, made + 1, `after ${wait}`);
    v.last().end();
  }
});

test('a hidden page does not try, and what waited too long meanwhile is given up on return', () => {
  const v = view();
  v.up();
  v.type('a');
  v.hide(true);
  v.last().end();
  assert.equal(v.type('b')[0], true);
  pass(50_000);
  assert.equal(v.sockets.length, 1);
  v.hide(false);
  assert.equal(v.sockets.length, 2);
  v.up();
  assert.deepEqual(v.pane, ['a', 'b']);
});

test('no more than 1,000 inputs or 100 KB are kept, and what is kept stays', () => {
  const v = view();
  v.up();
  v.last().end();
  for (let i = 0; i < MOST; i++) assert.equal(v.type('x')[0], true);
  assert.equal(v.type('y')[0], false);
  assert.equal(described(v.unsent), 'y');
  pass(250);
  v.up();
  assert.equal(v.pane.length, MOST);
  v.last().end();
  v.type('z');
  assert.equal(v.socket().send({type: 'paste', text: 'p'.repeat(100_000)}), false);
  pass(250);
  v.up();
  assert.equal(v.pane.at(-1), 'z');
});

test('a paste of any length goes over a live socket', () => {
  const v = view();
  v.up();
  assert.equal(v.socket().send({type: 'paste', text: 'p'.repeat(200_000)}), true);
  assert.equal(v.pane.length, 1);
});

test('a hub rolled back to one that remembers nothing gets none of what was kept, and then types as before', () => {
  const v = view();
  v.up();
  v.last().end();
  v.type('a');
  pass(250);
  v.up(['answers', 'composes']);
  assert.equal(described(v.unsent), 'a');
  v.type('b');
  assert.deepEqual(v.last().said, [{type: 'text', text: 'b', beat: Date.now(), n: 1}]);
});

test('a page whose name is not taken types without one, and what it just typed goes too', () => {
  const v = view();
  v.line.takes = false;
  v.up();
  v.type('a');
  v.last().hub({type: 'named', on: false, known: false});
  v.type('b');
  assert.deepEqual(v.inputs().map(m => [m.text, m.n, 'after' in m, 'kept' in m]), [['a', 1, false, false], ['b', 2, false, false]]);
  assert.deepEqual(v.unsent, []);
});

test('a page whose name is not taken any more sends nothing again', () => {
  const v = view();
  v.up();
  v.line.takes = false;
  v.type('a');
  v.last().end();
  v.type('b');
  pass(250);
  v.up();
  v.last().hub({type: 'named', on: false, known: false});
  assert.equal(described(v.unsent), 'ab');
  assert.deepEqual(v.inputs(), []);
});

test('a final end and typing turned off give up what is kept, and the next socket has a new name', () => {
  for (const end of [{type: 'gone', reason: 'this device was removed', final: true}, {type: 'machine', typing: false, why: 'off'}]) {
    const v = view({isFar: true});
    v.up();
    const first = v.last().said[0].name;
    v.line.takes = false;
    v.type('a');
    v.last().hub(end);
    assert.equal(described(v.unsent), 'a', end.type);
    v.line.takes = true;
    v.again();
    v.up();
    v.type('b');
    assert.notEqual(v.last().said[0].name, first);
    assert.deepEqual([v.pane, v.inputs()[0].n], [['b'], 1]);
  }
});

/** Brings the page to `full`, or to `shut` with its name said on the socket and not answered. */
const filled = {
  full: (v: ReturnType<typeof view>) => {
    v.up();
    v.line.answers = false;
    v.type('x'.repeat(MOST));
    assert.deepEqual(v.type('n'), [false]);
  },
  shut: (v: ReturnType<typeof view>) => {
    v.up();
    v.last().end();
    v.type('a');
    assert.equal(v.socket().send(tooMuch), false);
    v.line.answers = false;
    pass(250);
    v.up();
  },
};

test('typing turned off stops a page that is full, or shut with its name said', () => {
  for (const mode of ['full', 'shut'] as const) {
    const v = view({isFar: true});
    filled[mode](v);
    assert.equal(v.memory.mode(), mode);
    const {name} = v.last().said.find(m => m.type === 'name')!;
    v.last().hub({type: 'machine', host: 'attic', typing: false, why: 'off'});
    assert.equal(v.memory.mode(), 'stopped', mode);
    assert.equal(v.memory.hasMessage() || v.memory.isWaiting(), false);
    const typed = v.pane.length;
    v.last().end();
    v.line.answers = true;
    pass(5000);
    v.up();
    assert.notEqual(v.last().said.find(m => m.type === 'name')!.name, name, mode);
    assert.equal(v.pane.length, typed, 'nothing of it goes later');
  }
});

test('“not yet” as the first word of a fresh socket stops neither a page that is away nor one that is shut', () => {
  for (const mode of ['away', 'shut'] as const) {
    const v = view({isFar: true});
    v.up();
    const {name} = v.last().said.find(m => m.type === 'name')!;
    v.last().end();
    v.type('a');
    if (mode === 'shut') v.socket().send(tooMuch);
    pass(250);
    v.last().hub({type: 'machine', host: 'attic', typing: false, why: 'not yet'});
    assert.equal(v.memory.mode(), mode);
    v.last().hub({type: 'machine', host: 'attic', typing: true});
    v.up();
    assert.equal(v.last().said.find(m => m.type === 'name')!.name, name, mode);
    assert.deepEqual(v.pane, ['a'], mode);
    assert.equal(v.memory.mode(), 'open');
  }
});

test('a composed message on its way as the pane is left waits for its answer, also when the page is full', () => {
  const v = view();
  v.up();
  v.line.answers = false;
  const outcomes: Outcome[] = [];
  v.socket().send({type: 'paste', text: 'hello'}, undefined, o => outcomes.push(o));
  v.type('x'.repeat(MOST));
  assert.equal(v.memory.mode(), 'full');
  v.socket().close();
  assert.deepEqual([outcomes, v.last().isClosed], [[], false]);
  v.last().hub({type: 'typed', n: 1});
  assert.deepEqual(outcomes, [{how: 'typed'}]);
  assert.equal(v.last().isClosed, true);
});

test('a name that was stopped while the page was away is changed for a new one', () => {
  const v = view();
  v.up();
  v.type('a');
  [...v.names.values()][0].isStopped = true;
  v.last().end();
  v.type('b');
  pass(250);
  v.up();
  v.type('c');
  assert.equal(v.sockets.length, 3);
  v.up();
  v.type('d');
  assert.deepEqual(v.pane, ['a', 'd']);
});

test('a terminal made anew goes on with what the old one held; a pane left sends nothing later', () => {
  const v = view();
  v.up();
  v.line.takes = false;
  v.type('a');
  v.again();
  v.line.takes = true;
  v.up();
  assert.deepEqual([v.pane, v.unsent], [['a'], []]);
  v.last().end();
  v.type('b');
  v.socket().close();
  pass(120_000);
  assert.equal(v.sockets.length, 2);
  assert.equal(kept(), 0);
});

test('a composed message keeps its one end over a cut', () => {
  const v = view();
  v.up();
  const ends: string[] = [];
  const send = () => v.socket().send({type: 'send', text: 'm', files: []}, undefined, (end: Outcome) => ends.push(end.how));
  v.line.answers = false;
  send();
  v.last().end();
  pass(250);
  v.line.answers = true;
  v.up();
  assert.deepEqual([ends, v.pane], [['typed'], ['m']]);
  v.fails.set('m', {reason: 'at a prompt', fate: 'not_sent', blocked: true});
  send();
  v.last().end();
  send();
  v.socket().close();
  assert.deepEqual(ends, ['typed', 'refused', 'unconfirmed']);
  assert.deepEqual(v.unsent, []);
});

test('Refresh waits while something is kept back, and only then', () => {
  let told = 0;
  const forget = keptTyping.subscribe(() => told++);
  const v = view();
  v.up();
  v.type('a');
  assert.deepEqual([kept(), told], [0, 0], 'not at every key');
  v.last().end();
  v.type('b');
  assert.equal(kept(), 1);
  pass(250);
  v.up();
  assert.equal(kept(), 0);
  forget();
});
