// The terminal is measured again when its font comes (#2311): xterm keeps what it measured until
// its font options change.
import assert from 'node:assert/strict';
import {test} from 'node:test';
import {TERM_FONT} from '../src/fonts.ts';
import {followFont} from '../src/termFont.ts';

test('a font that comes is measured, also later, and not after the terminal is gone', async () => {
  const fonts = Object.assign(new EventTarget(), {load: async () => []});
  Object.assign(globalThis, {document: {fonts}});
  const set: (string | undefined)[] = [];
  const options = {set fontFamily(name: string | undefined) { set.push(name); }};
  let measured = 0;
  const unfollow = followFont({options}, () => measured++);
  await new Promise(next => setTimeout(next));
  assert.deepEqual(set, ['monospace', TERM_FONT]);
  fonts.dispatchEvent(new Event('loadingdone'));
  assert.equal(measured, 2);
  unfollow();
  fonts.dispatchEvent(new Event('loadingdone'));
  assert.equal(measured, 2);
});
