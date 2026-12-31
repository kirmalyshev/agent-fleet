import assert from 'node:assert/strict';
import {test} from 'node:test';
import {rest} from './fleetFixture.ts';
import {cutTables, fakeHub, overflow} from './harness.ts';
import {keptRecords} from './keptFixture.ts';

const {open} = fakeHub(path => ({'/board': rest(), '/kept': keptRecords()})[path]);
const empty = fakeHub(path => ({'/board': rest()})[path]);

for (const width of [390, 1440])
  test(`Worktrees: what was not removed, at ${width} px`, () =>
    open('#tab=worktrees&token=good', {viewport: {width, height: 900}}, async tab => {
      await tab.getByRole('heading', {name: 'Not removed'}).waitFor();
      // Above the trees: the operator's, and what the fleet tried and could not remove.
      for (const name of [/^Only you can decide · 33/, /^The fleet could not remove it · 16/])
        await tab.getByRole('heading', {name}).waitFor();
      // What is kept on purpose is folded under the trees.
      const folded = tab.getByRole('button', {name: /kept on purpose$/});
      assert.equal(await tab.getByRole('heading', {name: /removes it by itself later/}).count(), 0);
      assert.equal(await tab.locator('[data-kept]').count(), 5);
      await folded.press('Enter');
      await tab.getByRole('heading', {name: /^The fleet removes it by itself later · 159/}).waitFor();
      // Each of the operator's says who had it, its goal and what would go with it.
      const first = tab.locator('[data-kept]').first();
      await first.getByText('Last agent: no record').waitFor();
      await first.getByText(/^What would be lost is not known: /).waitFor();
      // The other lists are one line a reason, and open to 20 paths at a time.
      const line = tab.getByRole('button', {name: /^Files git cannot judge.*: 102/});
      // A row of the operator's gives its commands only when it is opened.
      assert.equal(await tab.locator('[data-command]').count(), 0);
      await tab.locator('[data-kept]').first().getByRole('button').first().press('Enter');
      await tab.locator('[data-command]').first().waitFor();
      // The size stays on one line.
      const size = tab.locator('[data-kept]').first().getByText(/ (GB|MB)$/);
      assert.ok((await size.boundingBox())!.height < 30);
      await line.press('Enter');
      await tab.getByRole('button', {name: 'Show 20 more of 82'}).waitFor();
      assert.equal(await tab.locator('[data-kept]').count(), 25);
      await tab.getByRole('button', {name: 'Show 20 more of 82'}).press('Enter');
      assert.equal(await tab.locator('[data-kept]').count(), 45);
      assert.deepEqual(await overflow(tab), []);
      // Only the block: the trees' tables under it shorten their own headers on a phone. With
      // letters wider than this machine's, as on a machine with other fonts.
      await tab.evaluate(() => { document.body.style.letterSpacing = '0.06em'; });
      assert.deepEqual(await tab.locator('[data-not-removed]').evaluateAll(blocks =>
        blocks.flatMap(block => [...block.querySelectorAll('*')])
          .filter(node => getComputedStyle(node).textOverflow === 'ellipsis' && node.scrollWidth > node.clientWidth)
          .map(node => node.textContent!.slice(0, 80))), []);
      await tab.evaluate(() => { document.body.style.letterSpacing = ''; });
      assert.equal(await tab.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
      if (width > 390) assert.equal(await tab.evaluate(cutTables), 0);
    }));

test('nothing kept, no block', () =>
  empty.open('#tab=worktrees&token=good', {}, async tab => {
    await tab.getByRole('heading', {level: 2}).first().waitFor();
    assert.equal(await tab.getByRole('heading', {name: 'Not removed'}).count(), 0);
  }));
