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

test('only the first open step says how', () => {
  const [machine, repository, co, agent] = firstSteps(board('----'), true);
  assert.equal(machine.command?.command, 'agent-fleet setup');
  assert.equal(machine.hint, "In the repository's checkout:");
  assert.deepEqual([repository, co, agent].map(s => [s.hint, s.command]), Array(3).fill([undefined, undefined]));
  const third = firstSteps(board('xx--'), true)[2];
  assert.deepEqual([third.hint, third.command?.command], [undefined, 'agent-fleet setup']);
});

test('the first agent: the field above on an empty Inbox, Start new beside questions', () => {
  const agent = (hasField: boolean) => firstSteps(board('xxx-', 'agent:h/main/coordinator'), hasField)[3];
  assert.equal(agent(true).command?.command, 'agent-fleet spawn o/r#ISSUE --as agent:h/main/me');
  assert.match(agent(true).hint!, /^Write what you want in the field above/);
  assert.match(agent(false).hint!, /^Press Start new/);
});

test('a coordinator that was up and is not is brought back by setup', () => {
  assert.equal(firstSteps(board('xxx-'), true)[3].command?.command, 'agent-fleet setup');
});

test('gone once all are done, and never shown by a hub that sends none', () => {
  assert.deepEqual(firstSteps(board('xxxx'), true), []);
  assert.deepEqual(firstSteps({state: {hosts: {}}} as unknown as Board, true), []);
});
