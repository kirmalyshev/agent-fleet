import assert from 'node:assert/strict';
import {test} from 'node:test';
import {answered, pressed, type Pressing, type PressBody} from '../src/goalsPress.ts';

const accept: PressBody = {do: 'accept', goal: 'goal:one', version: 2};
let n = 0;
const id = () => `p${++n}`;

test('a double press does nothing while the first is on its way, or once it is done', () => {
  const sending = pressed({at: 'idle'}, accept, id)!;
  assert.equal(pressed(sending, accept, id), null);
  const done = answered(sending, sending.press, {ok: true});
  assert.equal(done.at, 'done');
  assert.equal(pressed(done, accept, id), null);
});

test('a retry has the same id; other words are another press', () => {
  const first = pressed({at: 'idle'}, accept, id)!;
  const failed = answered(first, first.press, {ok: false, error: 'no'});
  assert.equal(pressed(failed, accept, id)!.press, first.press);
  assert.notEqual(pressed(failed, {...accept, version: 3} as PressBody, id)!.press, first.press);
});

test('a late word of an older press changes nothing', () => {
  const sending: Pressing = {at: 'sending', press: 'new', body: accept};
  assert.equal(answered(sending, 'old', {ok: true}), sending);
  assert.equal(answered({at: 'idle'}, 'old', {ok: false, error: 'no'}).at, 'idle');
});
