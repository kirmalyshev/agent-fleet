import assert from 'node:assert/strict';
import {test} from 'node:test';
import {FIELD_MARK, closed, edited, fill, fontFor, heading, heard, paneUrl, pasted, protocols, shownOf, sizeFor, stateOf, typed, type Seat} from '../src/panes.ts';

const seat = (over: Partial<Seat>): Seat => ({agent: 'agent:studio/acme/pay', role: 'domain-lead', domain: 'payments', host: 'studio', life: 'a', state: 'idle', reason: null, ...over});
const coordinator = seat({agent: 'agent:studio/acme/coordinator', role: 'root-coordinator', domain: null});

test('the coordinator is first and shown until another is asked for', () => {
  const slots = fill([], [seat({}), coordinator]);
  assert.deepEqual(slots.map(heading), ['Coordinator', 'pay']);
  assert.equal(shownOf(slots, null)!.key, 'coordinator');
  assert.equal(shownOf(slots, 'agent:studio/acme/pay')!.seat.agent, 'agent:studio/acme/pay');
  assert.equal(shownOf(slots, 'gone'), undefined);
  // A bare name is taken where one alone has it.
  assert.equal(shownOf(slots, 'pay')!.seat.agent, 'agent:studio/acme/pay');
  const twice = [...slots, {...shownOf(slots, 'pay')!, key: 'agent:attic/acme/pay', seat: {...shownOf(slots, 'pay')!.seat, agent: 'agent:attic/acme/pay'}}];
  assert.equal(shownOf(twice, 'pay'), undefined);
});

test('two leads of one domain, or of none, are both there under their own names', () => {
  for (const domain of ['payments', null]) {
    const slots = fill([], [coordinator, seat({domain}), seat({domain, agent: 'agent:studio/acme/refunds'})]);
    assert.deepEqual(slots.map(heading), ['Coordinator', 'pay', 'refunds']);
  }
});

test('a lead that was replaced or left stays in its place and says so', () => {
  const before = fill([], [coordinator, seat({})]);
  assert.equal(fill(before, [coordinator, seat({life: 'b'})])[1].replaced, 'agent:studio/acme/pay');
  const rotated = fill(before, [{...coordinator, agent: 'agent:studio/acme/coordinator-2'}, seat({})]);
  assert.equal(rotated[0].replaced, 'agent:studio/acme/coordinator');
  const gone = fill(before, [coordinator]);
  assert.equal(stateOf(gone[1]), 'gone');
  assert.equal(stateOf(fill(gone, [coordinator, seat({state: 'working'})])[1]), 'working');
});

test('arrows go by name, everything else as typed, and a paste as a paste', () => {
  assert.deepEqual(typed('\x1b[A'), {type: 'key', key: 'up'});
  assert.deepEqual(typed('\x1bOD'), {type: 'key', key: 'left'});
  for (const data of ['a', '\r', '\x1b', '\x03', '\t', '\x1b[H', '\x1b[1;5A']) assert.deepEqual(typed(data), {type: 'text', text: data});
  assert.deepEqual(pasted('one\r\ntwo\nthree'), {type: 'paste', text: 'one\rtwo\rthree'});
});

test('the token goes in the subprotocol and never in the address', () => {
  assert.deepEqual(protocols('a1'), ['agent-fleet.pane', 'token.6131']);
  assert.equal(paneUrl({protocol: 'https:', host: 'board'}, 'agent:h/s/a', 'e+1'), 'wss://board/board/pane?agent=agent%3Ah%2Fs%2Fa&life=e%2B1');
});

test('a frame is read, and a gone pane stays said after its socket closes', () => {
  assert.deepEqual(heard('{"type":"terminal.frame","width":80,"height":24,"bytes":"aGk="}'), {type: 'frame', cols: 80, rows: 24, bytes: new Uint8Array([104, 105])});
  assert.deepEqual(heard('{"type":"gone","reason":"the agent left"}'), {type: 'gone', why: 'the agent left'});
  assert.deepEqual(closed({state: 'gone', why: 'x'}), {state: 'gone', why: 'x'});
  assert.deepEqual(closed({state: 'live'}), {state: 'lost'});
});

test('the font shrinks to fit a wide pane, between the smallest and the largest', () => {
  assert.equal(fontFor({width: 793, height: 2000}, 100, 40), 13);
  assert.equal(fontFor({width: 100, height: 100}, 200, 50), 12);
  assert.equal(fontFor({width: 4000, height: 4000}, 80, 24), 15);
});

test('fitting asks for the size the box holds at a readable font', () => {
  const size = sizeFor({width: 358, height: 576});
  assert.deepEqual(size, {cols: 48, rows: 40});
  assert.ok(fontFor({width: 358, height: 576}, size.cols, size.rows) >= 12);
});

test("Android's field types what changed in it: what went from its end, then what came", () => {
  const held = (text: string) => FIELD_MARK + text;
  assert.equal(edited(held(''), held('l')), 'l');
  assert.equal(edited(held('lss'), held('ls')), '\x7f');
  assert.equal(edited(held('teh'), held('the')), '\x7f\x7fhe');
  assert.equal(edited(held('a'), held('привет')), '\x7fпривет');
  // A character of two code units is one Backspace.
  assert.equal(edited(held('🙂'), held('')), '\x7f');
  // In an empty field there is still the mark to take.
  assert.equal(edited(held(''), ''), '\x7f');
  assert.equal(edited(held(''), held('')), '');
  // Typed with the cursor before the mark.
  assert.equal(edited(held(''), `x${held('')}`), 'x');
});
