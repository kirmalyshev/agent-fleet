import assert from 'node:assert/strict';
import {test} from 'node:test';
import {closed, fill, fontFor, heard, largeOf, paneUrl, pasted, protocols, typed, type Seat} from '../src/panes.ts';

const seat = (over: Partial<Seat>): Seat => ({agent: 'agent:studio/acme/pay', role: 'domain-lead', domain: 'payments', host: 'studio', life: 'a', reason: null, ...over});
const coordinator = seat({agent: 'agent:studio/acme/coordinator', role: 'root-coordinator', domain: null});

test('the coordinator is first and large until another is asked for', () => {
  const slots = fill([], [seat({}), coordinator]);
  assert.deepEqual(slots.map(s => s.key), ['coordinator', 'lead payments']);
  assert.equal(largeOf(slots, null).key, 'coordinator');
  assert.equal(largeOf(slots, 'lead payments').key, 'lead payments');
  assert.equal(largeOf(slots, 'lead gone').key, 'coordinator');
});

test('a lead that was replaced or left stays in its place and says so', () => {
  const before = fill([], [coordinator, seat({})]);
  const replaced = fill(before, [coordinator, seat({agent: 'agent:studio/acme/pay-2', life: 'b'})]);
  assert.equal(replaced[1].replaced, 'agent:studio/acme/pay');
  assert.equal(replaced[1].seat.agent, 'agent:studio/acme/pay-2');
  assert.equal(fill(before, [coordinator, seat({life: 'b'})])[1].replaced, 'agent:studio/acme/pay');
  const gone = fill(before, [coordinator]);
  assert.equal(gone[1].isGone, true);
  assert.equal(fill(gone, [coordinator, seat({})])[1].isGone, false);
});

test('arrows go by name, everything else as typed, and a paste as a paste', () => {
  assert.deepEqual(typed('\x1b[A'), {type: 'key', key: 'up'});
  assert.deepEqual(typed('\x1bOD'), {type: 'key', key: 'left'});
  for (const data of ['a', '\r', '\x1b', '\x03', '\t', '\x1b[H', '\x1b[1;5A']) assert.deepEqual(typed(data), {type: 'text', text: data});
  assert.deepEqual(pasted('one\r\ntwo\nthree'), {type: 'paste', text: 'one\rtwo\rthree'});
});

test('the token goes in the subprotocol and never in the address', () => {
  assert.deepEqual(protocols('a1'), ['agent-fleet.pane', 'token.6131']);
  assert.equal(paneUrl({protocol: 'https:', host: 'board'}, 'agent:h/s/a'), 'wss://board/board/pane?agent=agent%3Ah%2Fs%2Fa');
});

test('a frame is read, and a gone pane stays said after its socket closes', () => {
  assert.deepEqual(heard('{"type":"terminal.frame","width":80,"height":24,"bytes":"aGk="}'), {type: 'frame', cols: 80, rows: 24, bytes: new Uint8Array([104, 105])});
  assert.deepEqual(heard('{"type":"gone","reason":"the agent left"}'), {type: 'gone', why: 'the agent left'});
  assert.deepEqual(closed({state: 'gone', why: 'x'}), {state: 'gone', why: 'x'});
  assert.deepEqual(closed({state: 'live'}), {state: 'lost'});
});

test('the font shrinks to fit a wide pane, between the smallest and the largest', () => {
  assert.equal(fontFor({width: 610, height: 2000}, 100, 40), 10);
  assert.equal(fontFor({width: 100, height: 100}, 200, 50), 6);
  assert.equal(fontFor({width: 4000, height: 4000}, 80, 24), 15);
});
