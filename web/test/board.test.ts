import assert from 'node:assert/strict';
import {test} from 'node:test';
import {age, inboxCount} from '../src/board.ts';
import {BOARD} from './fixture.ts';

test('the Inbox counts its own cards, where the fleet has no goal too', () => {
  const none = {rows: [], projects: [], counts: {goals: 0, waits: 0, still: 0, nobody: 0}, inbox: 0};
  assert.equal(inboxCount(BOARD), 1);
  assert.equal(inboxCount({...BOARD, goals: none as never}), 1);
});

test('an age reads as the CLI writes it', () => {
  assert.deepEqual([0, 59_000, 60_000, 3_900_000, 180_000_000].map(age), ['0s', '59s', '1m', '1h 05m', '2d']);
});
