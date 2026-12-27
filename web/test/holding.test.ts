import assert from 'node:assert/strict';
import {test} from 'node:test';
import {arrived, letGo, typedInto, type Held} from '../src/holding.ts';
import {typed} from '../src/panes.ts';

const enter = typed('\r');
/** `keys` typed one after the other while `uploading` are on their way. */
const after = (keys: string[], uploading: string[], held: Held = null) =>
  keys.reduce((now, key) => {
    const next = typedInto(now.held, typed(key), uploading);
    return {held: next.held, send: [...now.send, ...next.send]};
  }, {held, send: [] as ReturnType<typeof typed>[]});

test('with nothing uploading, and before an Enter, everything goes as typed', () => {
  assert.deepEqual(after(['a', '\r'], []), {held: null, send: [typed('a'), enter]});
  assert.deepEqual(after(['a', '\n'], ['f']), {held: null, send: [typed('a'), typed('\n')]});
});

test('an Enter waits for the file, and what is typed after it waits behind it, in order', () => {
  const now = after(['a', '\r', 'b', 'c'], ['f']);
  assert.deepEqual(now.send, [typed('a')]);
  assert.deepEqual(arrived(now.held, 'f', []), {held: null, send: [enter, typed('b'), typed('c')]});
});

test('it waits for every file that was uploading then, and a later Enter for what uploads by then', () => {
  const now = after(['\r', 'x', '\r', 'y'], ['f', 'g']);
  const first = arrived(now.held, 'f', ['g', 'late']);
  assert.deepEqual(first.send, []);
  const second = arrived(first.held, 'g', ['late']);
  assert.deepEqual(second.send, [enter, typed('x')]);
  assert.deepEqual(second.held, {waits: ['late'], queue: [enter, typed('y')]});
});

test('Escape and Ctrl+C take the Enter back and go no further, the next one does, and no later Enter submits', () => {
  for (const key of ['\x1b', '\x03']) {
    assert.deepEqual(after(['\r', 'a', '\r', key], ['f']), {held: null, send: [typed('a')]});
    assert.deepEqual(after(['\r', key, key], ['f']), {held: null, send: [typed(key)]});
  }
  assert.deepEqual(letGo(after(['\r', 'a', '\r'], ['f']).held), [typed('a')]);
});
