// The states of "Connect a phone" (#3175): every move of every state against the legal ones.
import assert from 'node:assert/strict';
import {test} from 'node:test';
import {CLOSED, minutesLeft, next, pairing, type Connect, type Move} from '../src/connect.ts';

const code = {link: 'agentfleet://pair?v=1', qr: ['1'], until: 1000, known: []};
const STATES: Connect[] = [
  {at: 'closed', attempt: 1},
  {at: 'asking', attempt: 1},
  {at: 'shown', attempt: 1, ...code},
  {at: 'over', attempt: 1},
  {at: 'paired', attempt: 1, name: 'pocket'},
  {at: 'failed', attempt: 1, why: 'off'},
];
const moves = (attempt: number): Move[] => [
  {do: 'ask', attempt},
  {do: 'show', attempt, ...code},
  {do: 'fail', attempt, why: 'off'},
  {do: 'expire', attempt},
  {do: 'pair', attempt, name: 'pocket'},
  {do: 'close', attempt},
];
const LEGAL = [
  'closed ask asking', 'over ask asking', 'paired ask asking', 'failed ask asking',
  'asking show shown', 'asking fail failed', 'shown expire over', 'shown pair paired', 'over pair paired',
  'closed close closed', 'asking close closed', 'shown close closed', 'over close closed', 'paired close closed', 'failed close closed',
];

test('the table lists every legal move and no other', () => {
  const made: string[] = [];
  for (const state of STATES) {
    // A press asks under a newer attempt; every other word is of the attempt that stands.
    for (const move of moves(1).map(m => (m.do === 'ask' ? {...m, attempt: 2} : m))) {
      const is = next(state, move);
      if (is !== state) made.push(`${state.at} ${move.do} ${is.at}`);
    }
  }
  assert.deepEqual(made.sort(), [...LEGAL].sort());
});

test('a late word of an older press is refused', () => {
  let state = next(CLOSED, {do: 'ask', attempt: 1});
  state = next(state, {do: 'close', attempt: 2});
  state = next(state, {do: 'ask', attempt: 3});
  assert.equal(next(state, {do: 'show', attempt: 1, ...code}), state);
  assert.equal(next(state, {do: 'fail', attempt: 1, why: 'older'}), state);
  const shown = next(state, {do: 'show', attempt: 3, ...code});
  assert.equal(next(shown, {do: 'expire', attempt: 1}), shown);
  assert.equal(next(shown, {do: 'pair', attempt: 1, name: 'pocket'}), shown);
});

test('a phone paired again is another pairing, and a minute begun is counted', () => {
  assert.notEqual(pairing({name: 'pocket', paired_at: '2026-01-01T00:00:00Z'}), pairing({name: 'pocket', paired_at: '2026-01-02T00:00:00Z'}));
  assert.deepEqual([600_000, 540_001, 1, 0].map(until => minutesLeft(until, 0)), [10, 10, 1, 0]);
});
