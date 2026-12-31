// The held board and the hub's changes make the next one (#3117).
import assert from 'node:assert/strict';
import {test} from 'node:test';
import {differing, isDelta, merge, next, type Change} from '../src/delta.ts';

const parse = (text: string) => JSON.parse(text) as Record<string, any>;
const HELD = '{"now":"1","findings":[1],"state":{"agents":{"a":{"n":1}},"tasks":{"t:1":{"n":1},"t:3":{"n":3}}}}';
const merged = (held: string, delta: Change[]) => merge(parse(held), {now: '2', since: 'x', delta});

test('new values, new keys in their place, removed keys, and the answer’s own time', () => {
  const board = merged(HELD, [
    {at: [], set: {findings: [2]}},
    {at: ['state', 'tasks'], set: {'t:2': {n: 2}, 't:3': null}, gone: ['t:1', 'never held']},
  ]);
  assert.equal(JSON.stringify(board), '{"now":"2","findings":[2],"state":{"agents":{"a":{"n":1}},"tasks":{"t:2":{"n":2},"t:3":null}}}');
});

test('what did not change is the same object, and the held board is as it was', () => {
  const held = parse(HELD);
  const board = merge(held, {now: '2', since: 'x', delta: [{at: ['state', 'tasks'], set: {'t:1': {n: 5}}}]});
  assert.equal(JSON.stringify(held), HELD);
  assert.equal(board.findings, held.findings);
  assert.equal(board.state.agents, held.state.agents);
  assert.equal(board.state.tasks['t:3'], held.state.tasks['t:3']);
  assert.notEqual(board.state.tasks, held.state.tasks);
  // Nothing new: nothing to draw.
  assert.equal(merge(held, {now: '3', since: 'x', delta: []}), held);
});

test('a key is only a key, also __proto__', () => {
  const board = merged(HELD, [{at: ['state', 'tasks'], set: parse('{"__proto__":{"n":9},"constructor":1}')}]);
  assert.equal(JSON.stringify(board.state.tasks), '{"__proto__":{"n":9},"constructor":1,"t:1":{"n":1},"t:3":{"n":3}}');
  const inside = merge(board, {since: 'x', delta: [{at: ['state', 'tasks', '__proto__'], set: {n: 8}}]});
  assert.equal(inside.state.tasks.n, undefined);
  assert.match(JSON.stringify(inside), /"__proto__":\{"n":8\}/);
});

test('a new key goes by code points, and `order` decides where it comes', () => {
  // By UTF-16 units the emoji would stand before U+FF01.
  const board = merged('{"m":{"a":1,"\u{FF01}":2}}', [{at: ['m'], set: {'\u{1F600}': 3}}]);
  assert.deepEqual(Object.keys(board.m), ['a', '\u{FF01}', '\u{1F600}']);
  const ordered = merged('{"m":{"z":1,"c":3}}', [{at: ['m'], set: {b: 2}, order: ['z', 'b', 'c']}]);
  assert.deepEqual(Object.entries(ordered.m), [['z', 1], ['b', 2], ['c', 3]]);
});

test('keys that are whole numbers are no difference', () => {
  const board = merged('{"m":{"10":1,"9":1,"a":1}}', [{at: ['m'], set: {'100': 2, 'B': 3}}]);
  assert.deepEqual(differing(board, parse('{"m":{"10":1,"100":2,"9":1,"B":3,"a":1}}')), []);
});

test('the entries that differ are named and what is in them is not', () => {
  const held = parse(HELD);
  assert.deepEqual(differing(held, parse(HELD.replace('"now":"1",', ''))), []);
  const other = parse('{"now":"1","findings":[1],"peers":["secret"],"state":{"agents":{"a":{"n":"secret"}},"tasks":{"t:3":{"n":3}}}}');
  assert.deepEqual(differing(held, other), ['state/agents/a', 'state/tasks/t:1', 'peers']);
  assert.deepEqual(differing(parse('{"m":{"a":1,"b":2}}'), parse('{"m":{"b":2,"a":1}}')), ['m/:order']);
});

test('a wrong merge gives the hub’s whole board, and changes that do not fit ask for it', () => {
  const held = parse('{"state":{"a":1}}');
  const delta = [{at: ['state'], set: {a: 2}}];
  assert.deepEqual(next(held, 'x', {now: '2', since: 'x', delta, whole: {state: {a: 2}}}), {board: {state: {a: 2}}, wrong: []});
  assert.deepEqual(next(held, 'x', {now: '2', since: 'x', delta, whole: {state: {a: 3}}}), {board: {now: '2', state: {a: 3}}, wrong: ['state/a']});
  const misfit = {now: '2', since: 'x', delta: [{at: ['state', 'tasks'], set: {a: 2}}]};
  assert.deepEqual(next(held, 'x', misfit), {board: null, wrong: ['state/tasks']});
  assert.deepEqual(next(held, 'x', {...misfit, whole: {state: {}}}), {board: {now: '2', state: {}}, wrong: ['state/tasks']});
  assert.deepEqual(next(null, null, misfit), {board: null, wrong: ['board']});
  assert.deepEqual(next(held, 'x', {since: 'x', delta: [{at: ['state'], order: ['b']}]}).wrong, ['state/:order']);
  assert.equal(isDelta(held), false);
});

test('changes since another board than the held one are not merged', () => {
  const held = {state: {a: 1}};
  const answer = {since: 'W/"1"', delta: [{at: ['state'], set: {a: 2}}]};
  assert.deepEqual(next(held, '"1"', answer), {board: {state: {a: 2}}, wrong: []});
  assert.deepEqual(next(held, 'W/"2"', answer), {board: null, wrong: ['since']});
  assert.deepEqual(next(held, null, answer), {board: null, wrong: ['since']});
});
