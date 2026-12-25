import assert from 'node:assert/strict';
import {test} from 'node:test';
import type {Board} from '../src/board.ts';
import {firstSteps} from '../src/firstSteps.ts';

const board = (ticks: string, coordinator: string | null = null) => {
  const [machine, repository, co, agent] = [...ticks].map(c => c === 'x');
  return {
    state: {first_steps: {machine, repository, coordinator: co, agent}, hosts: {h: {repos: ['o/r']}}},
    given: {coordinator, sent: []},
  } as unknown as Board;
};

test('each open step says how, a done one does not', () => {
  const [machine, repository, co, agent] = firstSteps(board('x---'));
  assert.deepEqual([machine.done, machine.command], [true, undefined]);
  assert.equal(repository.command?.command, 'agent-fleet setup');
  assert.equal(co.command?.command, 'agent-fleet setup');
  assert.equal(agent.command, undefined);
});

test('the first agent is offered with the connected repository, beside the coordinator', () => {
  const agent = firstSteps(board('xxx-', 'agent:h/main/coordinator'))[3];
  assert.equal(agent.command?.command, 'agent-fleet spawn o/r#ISSUE --as agent:h/main/me');
});

test('gone once all are done, and never shown by a hub that sends none', () => {
  assert.deepEqual(firstSteps(board('xxxx')), []);
  assert.deepEqual(firstSteps({state: {hosts: {}}} as unknown as Board), []);
});
