import assert from 'node:assert/strict';
import {test} from 'node:test';
import {readAddress} from '../src/address.ts';

test('the new-ask link keeps its token out of the address and lands on its tab', () => {
  assert.deepEqual(readAddress('#tab=inbox&token=s3cret', 'agents'), {tab: 'inbox', card: null, token: 's3cret', replace: '#inbox'});
});

test('a bare token link lands on the tab shown last', () => {
  assert.deepEqual(readAddress('#token=abc', 'agents'), {tab: 'agents', card: null, token: 'abc', replace: '#agents'});
});

test('a tab and a card each have an address, left as they are', () => {
  assert.deepEqual(readAddress('#kanban', null), {tab: 'kanban', card: null, token: null, replace: null});
  assert.deepEqual(readAddress('#inbox/01ABC', null), {tab: 'inbox', card: '01ABC', token: null, replace: null});
  assert.equal(readAddress('#inbox/task%2F7', null).card, 'task/7');
});

test('an unknown or damaged address opens Inbox', () => {
  assert.deepEqual(readAddress('#tab=nonsense&token=abc', 'hosts'), {tab: 'inbox', card: null, token: 'abc', replace: '#inbox'});
  for (const hash of ['#nonsense', '#%', '#/', '#tab=nonsense', '#tab=']) {
    assert.deepEqual(readAddress(hash, 'hosts'), {tab: 'inbox', card: null, token: null, replace: '#inbox'}, hash);
  }
});

test('a token link that names an unknown tab opens Inbox', () => {
  assert.deepEqual(readAddress('#tab=nonsense', 'hosts'), {tab: 'inbox', card: null, token: null, replace: '#inbox'});
});

test('no address: the tab shown last, or Inbox', () => {
  assert.deepEqual(readAddress('', 'hosts'), {tab: 'hosts', card: null, token: null, replace: '#hosts'});
  assert.equal(readAddress('', 'gone').tab, 'inbox');
  assert.equal(readAddress('', null).tab, 'inbox');
});
