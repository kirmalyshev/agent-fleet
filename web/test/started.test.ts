import assert from 'node:assert/strict';
import {test} from 'node:test';
import type {Started} from '../src/board.ts';
import {agentSays, startedTree, taskSays} from '../src/started.ts';

const agent = (id: string, by: string, state: string | null = 'working', ...tasks: string[]): Started => ({id, by, host: 'studio', state, tasks: tasks.map((state, i) => ({id: `task:o/r#${i}`, title: 't', state}))});

test('each agent stands under the one that linked it, and two that name each other are still listed', () => {
  const rows = startedTree([agent('b', 'lead'), agent('lead', 'root'), agent('c', 'b'), agent('x', 'y'), agent('y', 'x')]);
  assert.deepEqual(rows.map(r => [r.agent.id, r.depth]), [['lead', 0], ['b', 1], ['c', 2], ['x', 0], ['y', 1]]);
});

test('an agent says what came of its tasks, else what it is doing', () => {
  assert.equal(agentSays(agent('a', 'r', 'idle', 'completed')).word, 'done');
  assert.equal(agentSays(agent('a', 'r', 'idle', 'completed', 'failed')).word, 'failed');
  assert.equal(agentSays(agent('a', 'r', 'blocked', 'working')).word, 'blocked');
  assert.equal(agentSays(agent('a', 'r', null)).word, 'not up');
});

test('a task with nobody on it says how far it got, never done', () => {
  assert.equal(taskSays({state: 'read', outcome: 'unlinked'}).word, 'Read by the coordinator');
  assert.equal(taskSays({state: 'read'}).word, 'Read by the coordinator');
  assert.equal(taskSays({state: 'read', outcome: 'done'}).word, 'Done');
  assert.equal(taskSays({state: 'delivered', outcome: 'working'}).word, 'Working');
});
