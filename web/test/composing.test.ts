// A pane composer's keys (#1465), with no page.
import assert from 'node:assert/strict';
import {test} from 'node:test';
import {KEPT, recalled, remembered, sends} from '../src/composing.ts';

const enter = {key: 'Enter', shiftKey: false, altKey: false, isComposing: false, keyCode: 13};

test('Enter sends on a computer; not with Shift, not on a phone, never as it ends composing', () => {
  assert.ok(sends(enter, false));
  assert.ok(!sends({...enter, shiftKey: true}, false));
  assert.ok(!sends(enter, true));
  assert.ok(!sends({...enter, isComposing: true}, false));
  assert.ok(!sends({...enter, keyCode: 229}, false));
});

test('↑ from an empty field walks back through what was sent, and ↓ forward to empty again', () => {
  const sent = ['one', 'two'];
  assert.equal(recalled(sent, 'half', null, -1), null, 'a field with text is its own');
  assert.equal(recalled(sent, '', null, 1), null);
  assert.deepEqual(recalled(sent, '', null, -1), {draft: 'two', at: 1});
  assert.deepEqual(recalled(sent, 'two', 1, -1), {draft: 'one', at: 0});
  assert.equal(recalled(sent, 'one', 0, -1), null);
  assert.deepEqual(recalled(sent, 'two', 1, 1), {draft: '', at: null});
  assert.equal(recalled(sent, 'two, edited', 1, -1), null, 'an edited one is the field’s');
});

test('what was sent is kept newest last, once each, up to a limit', () => {
  assert.deepEqual(remembered(['a', 'b'], 'a'), ['b', 'a']);
  assert.equal(remembered(Array.from({length: KEPT}, (_, i) => `${i}`), 'new').length, KEPT);
});
