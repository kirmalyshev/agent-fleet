import assert from 'node:assert/strict';
import {test} from 'node:test';
import {composed, heldIn, inserted, labelFor, moved, plain, waits, type Attached} from '../src/attach.ts';

const file = (label: string, more: Partial<Attached> = {}): Attached => ({key: label, label, size: 1, isPicture: false, phase: 'uploading', part: 0, ...more});
const MARKER = '[file "a.png" af:01ARZ3NDEKTSV4RRFFQ69G5FAV.png]';

test('a file moves only as the table says', () => {
  const failed = moved(file('a'), {do: 'fail', error: 'no'});
  assert.equal(failed.phase, 'failed');
  assert.equal(moved(failed, {do: 'done', file: 'x', marker: 'y'}), failed);
  const done = moved(moved(failed, {do: 'retry'}), {do: 'done', file: 'x', marker: 'y'});
  assert.equal(done.phase, 'done');
  for (const move of [{do: 'fail', error: 'late'}, {do: 'retry'}, {do: 'part', part: 0.5}] as const) assert.equal(moved(done, move), done);
});

test('a name stands where the file was put, and a send puts its reference there', () => {
  const at = inserted('see  today', 4, 4, '[a.png]');
  assert.equal(at.text, 'see [a.png] today');
  assert.equal(at.caret, 11);
  assert.equal(inserted('', 0, 0, '[b]').text, '[b] ');
  const files = [file('a.png', {phase: 'done', marker: MARKER})];
  assert.equal(composed(at.text, files), `see ${MARKER} today`);
  assert.equal(composed('see today', files), 'see today');
  assert.deepEqual(heldIn('see today', files), []);
  assert.equal(plain(composed(at.text, files)), 'see [a.png] today');
  assert.equal(plain(MARKER.replace(']', ' at /x/y.png]')), '[a.png]');
});

test('no two files of a field share a name, and a bracket cannot end one', () => {
  assert.equal(labelFor('image.png', [file('image.png'), file('image.png 2')]), 'image.png 3');
  assert.equal(labelFor('a]\n[b', []), 'a_b');
});

test('a send waits for its files, and only for those the text still holds', () => {
  assert.equal(waits('[a] [b]', [file('a'), file('b')]), 'Waiting for 2 files to upload.');
  assert.match(waits('[a]', [file('a', {phase: 'failed', error: 'too big'})])!, /a was not uploaded: too big/);
  assert.equal(waits('none', [file('a')]), null);
});
