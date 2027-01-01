// What a waiting task says on the board (#3241), and that the Tasks tab filters by it. Invented data.
import assert from 'node:assert/strict';
import {test} from 'node:test';
import type {Board} from '../src/board.ts';
import {kanbanCards, type Fleet} from '../src/kanban.ts';
import {taskChoices, taskRows} from '../src/tables.ts';
import {NO_VIEW} from '../src/taskView.ts';
import {waitWords, type TaskWait} from '../src/waits.ts';

const now = new Date(2026, 5, 10, 15, 0).getTime();
const at = (day: number, hour: number) => new Date(2026, 5, day, hour, 0).toISOString();
const wait = (more: Partial<TaskWait>): TaskWait => ({kind: 'outside', who: 'Acme Pay support', what: 'a key', since: at(10, 11), timed: true, idle: true, holds: true, ...more});

test('each kind says for whom, and only what helps', () => {
  assert.equal(waitWords(wait({again: at(10, 16)}), now), 'Waits for Acme Pay support, outside the fleet · since 11:00 · next look 16:00 · no agent works on it');
  assert.equal(waitWords(wait({idle: false}), now), 'Waits for Acme Pay support, outside the fleet · since 11:00 · no next look set');
  assert.equal(waitWords(wait({kind: 'inside', who: 'catalogue-lead'}), now), 'Waits for catalogue-lead · since 11:00');
  assert.equal(waitWords(wait({kind: 'inside', who: 'acme/shop#44', since: undefined, timed: false}), now), 'Waits for acme/shop#44');
  assert.equal(waitWords(wait({kind: 'operator', who: null}), now), 'Waits for you · since 11:00');
  assert.equal(waitWords(wait({kind: 'not-said', who: null, since: at(9, 11), again: at(11, 9)}), now), 'Waits, for whom is not said · since 9 Jun 11:00 · next look 11 Jun 09:00');
});

test('a task in work that waits is listed and filtered as waits; a hub from before says nothing', () => {
  const owned = {phase: {kind: 'owned', owner: 'agent:studio/acme/amy', sub: 'working'}, since: at(10, 9)};
  const board = {state: {roles: {}, agents: {}, tasks: {'task:shop/1': owned, 'task:shop/2': owned}}, waits: {'task:shop/1': wait({})}} as unknown as Board;
  const states = (b: Board, state: string[]) => taskRows(b, '', false, now, {...NO_VIEW, state}).rows.map(r => `${r.id} ${r.state}`);
  assert.deepEqual(taskChoices(board, NO_VIEW).state, ['working', 'waits']);
  assert.deepEqual(states(board, ['waits']), ['task:shop/1 waits']);
  assert.deepEqual(states(board, ['working']), ['task:shop/2 working']);
  assert.deepEqual(states({...board, waits: undefined}, []), ['task:shop/1 working', 'task:shop/2 working']);
  // A question to its lead or the operator while its agent works: the hub says it holds nothing.
  assert.deepEqual(states({...board, waits: {'task:shop/1': wait({holds: false})}}, []), ['task:shop/1 working', 'task:shop/2 working']);
});

test('a Kanban card carries the wait, and none behind an older hub', () => {
  const state = {agents: {}, tasks: {'task:shop/1': {phase: {kind: 'queued'}, since: at(10, 9)}}} as unknown as Fleet;
  assert.equal(kanbanCards(state, now, {'task:shop/1': wait({})})[0].wait?.who, 'Acme Pay support');
  assert.equal(kanbanCards(state, now)[0].wait, undefined);
});
