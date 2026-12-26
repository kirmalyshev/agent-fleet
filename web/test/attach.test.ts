import assert from 'node:assert/strict';
import {test} from 'node:test';
import {composed, isUploading, moved, parsed, plain, type Attached} from '../src/attach.ts';

const file = (more: Partial<Attached> = {}): Attached => ({key: 'k', label: 'a.png', size: 1, isPicture: true, phase: 'uploading', part: 0, ...more});
const MARKER = '[file "a.png" af:01ARZ3NDEKTSV4RRFFQ69G5FAV.png]';

test('a file moves only as the table says', () => {
  const failed = moved(file(), {do: 'fail', error: 'no'});
  assert.equal(failed.phase, 'failed');
  assert.equal(moved(failed, {do: 'done', file: 'x', marker: 'y'}), failed);
  const done = moved(file(), {do: 'done', file: 'x', marker: 'y'});
  assert.equal(moved(done, {do: 'fail', error: 'late'}), done);
});

test('the references go after the text, each on its own line, and a message may be files alone', () => {
  const done = file({phase: 'done', marker: MARKER});
  assert.equal(composed('see this \n', [done, done]), `see this\n${MARKER}\n${MARKER}`);
  assert.equal(composed('', [done]), MARKER);
  assert.equal(composed('words', [file()]), 'words');
  assert.ok(isUploading([done, file()]));
  assert.ok(!isUploading([done]));
});

test('a sent text is taken apart into its words and files', () => {
  assert.deepEqual(parsed(`see\n${MARKER}`), {words: 'see', files: [{name: 'a.png', file: '01ARZ3NDEKTSV4RRFFQ69G5FAV.png', isPicture: true}]});
  assert.equal(plain(MARKER.replace(']', ' at /x/y.png]')), 'a.png');
  assert.equal(plain('Keep it — two\n\nlines'), 'Keep it — two\n\nlines');
});
