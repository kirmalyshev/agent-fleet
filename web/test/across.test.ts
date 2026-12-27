import assert from 'node:assert/strict';
import {test} from 'node:test';
import {acrossLine, acrossRows, linkLine, person, refLink, REST_ROWS, waitsHere} from '../src/across.ts';
import {ACROSS, acrossAt} from './acrossFixture.ts';

test('failed first, then the unanswered, both the oldest first, then what is new', () => {
  const {rows, waiting, failed, isCut} = acrossRows(ACROSS, () => true, Date.now());
  assert.deepEqual(rows.map(t => t.key), ['failed', 'late', 'asked', 'unread', 'answer', 'answered']);
  assert.deepEqual([waiting, failed, isCut], [2, 1, false]);
});

test('what was read or answered a day ago is left out, and the rest is cut at its limit', () => {
  const old = {...ACROSS.answer, since: acrossAt(30 * 60), phase: {state: 'read' as const, at: acrossAt(25 * 60)}};
  assert.equal(acrossRows({old}, () => true, Date.now()).rows.length, 0);
  const many = Object.fromEntries(Array.from({length: REST_ROWS + 1}, (_, i) => [`n${i}`, ACROSS.unread]));
  const {rows, isCut} = acrossRows(many, () => true, Date.now());
  assert.deepEqual([rows.length, isCut], [REST_ROWS, true]);
});

test('the line counts questions, and failed ones apart', () => {
  assert.equal(acrossLine(2, 1), 'Messages to and from another fleet. 2 questions wait for an answer, 1 did not arrive.');
  assert.equal(acrossLine(1, 0), 'Messages to and from another fleet. 1 question waits for an answer.');
  assert.equal(acrossLine(0, 0), 'Messages to and from another fleet. Nothing waits for an answer.');
});

test('names, refs and links as a person reads them', () => {
  assert.deepEqual([person('peer:studio/api-lead'), person('agent:h/s/lead')], ['api-lead at studio', 'lead']);
  assert.equal(refLink('acme/widgets#4'), 'https://github.com/acme/widgets/issues/4');
  assert.deepEqual([refLink('https://evil.example'), refLink('task:acme/x')], [null, null]);
  assert.equal(linkLine({name: 'studio', connected: true}), 'studio: connected');
  assert.match(linkLine({name: 'studio', connected: false, since: acrossAt(1)}), /^studio: not connected since \d\d:\d\d$/);
});

test('only what the other fleet asked somebody here waits here', () => {
  assert.deepEqual(Object.keys(ACROSS).filter(k => waitsHere(ACROSS[k])), ['asked']);
});
