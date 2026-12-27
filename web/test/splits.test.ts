import assert from 'node:assert/strict';
import {test} from 'node:test';
import {added, beside, shows, without} from '../src/splits.ts';

test('an address takes the focused pane, or moves the focus to the pane that has it', () => {
  assert.deepEqual(shows([], null, 'a'), ['a']);
  assert.deepEqual(shows(['a', 'b'], 'b', 'c'), ['a', 'c']);
  assert.deepEqual(shows(['a', 'b'], 'b', 'a'), ['a', 'b']);
  assert.deepEqual(shows(['a', 'b'], 'b', null), ['a', 'b']);
  // The address still names the pane just closed.
  assert.deepEqual(shows(['a'], 'b', 'b'), ['a']);
});

test('a split adds the next one not shown, beside the focused pane, up to three', () => {
  assert.deepEqual(added(['a', 'c'], 'a', ['a', 'b', 'c']), {panes: ['a', 'b', 'c'], key: 'b'});
  assert.equal(added(['a', 'b', 'c'], 'a', ['a', 'b', 'c', 'd']), null);
  assert.equal(added(['a'], 'a', ['a']), null);
});

test('closing gives the focus to the pane before, and keeps the last one', () => {
  assert.deepEqual(without(['a', 'b', 'c'], 'b'), {panes: ['a', 'c'], next: 'a'});
  assert.deepEqual(without(['a', 'b'], 'a'), {panes: ['b'], next: 'b'});
  assert.equal(without(['a'], 'a'), null);
  assert.equal(beside(['a', 'b', 'c'], 'c', 1), 'a');
  assert.equal(beside(['a', 'b', 'c'], 'a', -1), 'c');
});
