import assert from 'node:assert/strict';
import {test} from 'node:test';
import type {Given} from '../src/board.ts';
import {cleanupOf, cleanupState, cleanupTask} from '../src/cleanup.ts';

const given = (text: string, more: Partial<Given> = {}): Given => ({id: 'm', press: 'p', text, since: '', state: 'read', ...more});

test('the text of a task gives back its repository, with a space or a quote in the path', () => {
  for (const [host, path] of [['studio', '/a/shop'], ['the mini', '/a/my shop'], ['studio', '/a/"quoted"\\shop']]) {
    assert.deepEqual(cleanupOf(cleanupTask(host, path)), {host, path});
  }
  assert.equal(cleanupOf('Set up cleanup for my laptop'), null);
});

test('a row is told only by its own host and path, whatever the wording after them', () => {
  const sent = [given(`${cleanupTask('studio', '/a/shop-old').split(':')[0]}: other words later`)];
  assert.equal(cleanupState(sent, 'studio', '/a/shop-old').at, 'coordinator');
  assert.equal(cleanupState(sent, 'studio', '/a/shop').at, 'offer');
  assert.equal(cleanupState(sent, 'mini', '/a/shop-old').at, 'offer');
});

test('the row follows the newest task, and offers again when its work ended', () => {
  const text = cleanupTask('studio', '/a/shop');
  const agent = {id: 'agent:studio/shop/scripts', by: 'coordinator', host: 'studio', state: 'working', tasks: []};
  const at = (more: Partial<Given>) => cleanupState([given(text, more), given(text)], 'studio', '/a/shop').at;
  assert.equal(at({outcome: 'working', agents: [agent]}), 'agent');
  assert.equal(at({outcome: 'unlinked'}), 'coordinator');
  assert.equal(at({outcome: 'done', agents: [agent]}), 'offer');
  assert.equal(at({outcome: 'failed'}), 'offer');
  assert.equal(at({state: 'dead'}), 'offer');
});
