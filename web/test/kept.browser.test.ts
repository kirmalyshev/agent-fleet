import assert from 'node:assert/strict';
import {test} from 'node:test';
import {rest} from './fleetFixture.ts';
import {cutTables, fakeHub, overflow, shortened} from './harness.ts';
import {keptRecords} from './keptFixture.ts';

const {open} = fakeHub(path => ({'/board': rest(), '/kept': keptRecords()})[path]);
const empty = fakeHub(path => ({'/board': rest()})[path]);

for (const width of [390, 1440])
  test(`Worktrees: what was not removed, at ${width} px`, () =>
    open('#tab=worktrees&token=good', {viewport: {width, height: 900}}, async tab => {
      await tab.getByRole('heading', {name: 'Not removed'}).waitFor();
      for (const name of [/^Only you can decide · 33/, /^The fleet removes it by itself later · 159/, /^The fleet does not touch it · 216/])
        await tab.getByRole('heading', {name}).waitFor();
      // The second and third lists are one line a reason, and open to 20 paths at a time.
      const line = tab.getByRole('button', {name: /^Files git cannot judge.*: 102/});
      assert.equal(await tab.locator('[data-kept]').count(), 20);
      await line.press('Enter');
      await tab.getByRole('button', {name: 'Show 20 more of 82'}).waitFor();
      assert.equal(await tab.locator('[data-kept]').count(), 40);
      await tab.getByRole('button', {name: 'Show 20 more of 82'}).press('Enter');
      assert.equal(await tab.locator('[data-kept]').count(), 60);
      assert.deepEqual(await overflow(tab), []);
      assert.deepEqual(await tab.evaluate(shortened), []);
      assert.equal(await tab.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
      if (width > 390) assert.equal(await tab.evaluate(cutTables), 0);
    }));

test('nothing kept, no block', () =>
  empty.open('#tab=worktrees&token=good', {}, async tab => {
    await tab.getByRole('heading', {level: 2}).first().waitFor();
    assert.equal(await tab.getByRole('heading', {name: 'Not removed'}).count(), 0);
  }));
