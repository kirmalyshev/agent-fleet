import assert from 'node:assert/strict';
import {test} from 'node:test';
import {age, tabCounts} from '../src/board.ts';
import {BOARD} from './fixture.ts';

test('each tab counts what it lists', () => {
  assert.deepEqual(tabCounts(BOARD), {inbox: 1, kanban: 2, tree: 1, agents: 2, worktrees: 2, tasks: 2, resources: 1, findings: 3, doorbells: 1, hosts: 2});
});

test('an age reads as the CLI writes it', () => {
  assert.deepEqual([0, 59_000, 60_000, 3_900_000, 180_000_000].map(age), ['0s', '59s', '1m', '1h 05m', '2d']);
});
