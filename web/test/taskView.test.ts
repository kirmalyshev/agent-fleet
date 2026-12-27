import assert from 'node:assert/strict';
import {test} from 'node:test';
import {readAddress} from '../src/address.ts';
import {NO_VIEW, readView, viewAddress, type TaskView} from '../src/taskView.ts';

test('a view comes back from its address, also with marks an address gives a meaning', () => {
  const view: TaskView = {state: ['working', 'input-required'], owner: ['agent:h/r/amy', '-'], project: ['shop'], q: 'a&b=c % #7/8', sort: {key: 'since', isDescending: true}};
  const {tab, card, replace} = readAddress(`#${viewAddress(view)}`, null);
  assert.deepEqual([tab, replace], ['tasks', null]);
  assert.deepEqual(readView(card), view);
});

test('nothing set is the tab’s bare address', () => {
  assert.equal(viewAddress(NO_VIEW), 'tasks');
  assert.deepEqual(readView(null), NO_VIEW);
});

test('what an address does not know is left out', () => {
  assert.deepEqual(readView('sort=nonsense&colour=red'), NO_VIEW);
  assert.deepEqual(readView('%&sort=-'), NO_VIEW);
});
