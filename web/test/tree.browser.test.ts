import assert from 'node:assert/strict';
import {beforeEach, test} from 'node:test';
import {fleet} from './fleetFixture.ts';
import {soon} from './clock.ts';
import {cutTables, fakeHub, overflow, unfold} from './harness.ts';

let data = fleet();
const {open} = fakeHub(path => (path === '/board' ? data : undefined));
const row = (name: string | RegExp) => ({name});
beforeEach(() => {
  data = fleet();
});

test('the tree opens what has agents, folds what is quiet, and a task with a web address is a link', () =>
  open('#tab=tree&token=good', {}, async tab => {
    await tab.getByText('fix/418-basket-survives-the-payment-redirect').waitFor();
    await tab.getByText('checkout-implementer-with-a-very-long-name').waitFor();
    await tab.getByText('2 quiet worktrees').waitFor();
    assert.equal(await tab.getByText('chore/remove-the-old-seasonal-banner-for-good').count(), 0);
    const link = tab.locator('a[href="https://example.com/acme/storefront/issues/418"]');
    assert.equal(await link.getAttribute('target'), '_blank');
    await tab.getByText('1 open task needs an owner').click();
    await tab.getByText('Show the delivery price before the last step').waitFor();
    assert.equal(await tab.locator('a[href^="javascript"]').count(), 0);
  }));

test('what a person opened or closed stays so across a refresh and a tab change', () =>
  open('#token=good', {}, async tab => {
    await unfold(tab);
    await tab.getByRole('link', row(/^Tree\b/)).click();
    await tab.getByText('2 quiet worktrees').click();
    await tab.getByText('chore/remove-the-old-seasonal-banner-for-good').waitFor();
    await tab.getByText('fix/418-basket-survives-the-payment-redirect').click();
    await tab.getByRole('tree').getByText('payments-reviewer').waitFor({state: 'hidden'});
    data.state.agents['agent:studio/storefront/payments-reviewer'].state = 'blocked';
    data.state.tasks['task:acme/storefront#421'].title = 'A new title after the refresh';
    await tab.getByText('1 open task needs an owner').click();
    await soon(tab, tab.getByText('A new title after the refresh').waitFor());
    await unfold(tab);
    await tab.getByRole('link', row(/^Worktrees\b/)).click();
    await unfold(tab);
    await tab.getByRole('link', row(/^Tree\b/)).click();
    await tab.getByText('chore/remove-the-old-seasonal-banner-for-good').waitFor();
    assert.equal(await tab.getByRole('tree').getByText('payments-reviewer').isVisible(), false);
  }));

test('a branch clicked twice between two draws keeps the second click', () =>
  open('#token=good', {}, async tab => {
    await unfold(tab);
    await tab.getByRole('link', row(/^Tree\b/)).click();
    const branch = tab.getByText('fix/418-basket-survives-the-payment-redirect');
    const quiet = tab.getByText('2 quiet worktrees');
    for (const node of [branch, quiet]) {
      await node.click();
      await node.click();
    }
    await unfold(tab);
    await tab.getByRole('link', row(/^Worktrees\b/)).click();
    await unfold(tab);
    await tab.getByRole('link', row(/^Tree\b/)).click();
    await tab.getByRole('tree').getByText('payments-reviewer').waitFor();
    assert.equal(await tab.getByText('chore/remove-the-old-seasonal-banner-for-good').isVisible(), false);
  }));

test('the filter, and what an empty tree says', async () => {
  await open('#token=good', {}, async tab => {
    await unfold(tab);
    await tab.getByRole('link', row(/^Tree\b/)).click();
    // The Inbox has a Filter box too: typing into it while the tab changes loses the text.
    await tab.getByRole('heading', {level: 1, name: 'Tree'}).waitFor();
    await tab.getByRole('textbox', {name: 'Filter'}).fill('no such thing');
    await tab.getByRole('heading', {name: 'Nothing matches the filter'}).waitFor();
    await tab.getByRole('textbox', {name: 'Filter'}).fill('export-helper');
    await tab.getByText('Outside a known worktree').waitFor();
  });
  data = {...fleet(), state: {...fleet().state, worktrees: {}, agents: {}, tasks: {}}, worktree_of: {}};
  await open('#token=good', {}, async tab => {
    await unfold(tab);
    await tab.getByRole('link', row(/^Tree\b/)).click();
    await tab.getByRole('heading', {name: 'No worktrees reported yet'}).waitFor();
  });
});

test('the worktrees table: paths under ~/, quiet ones built only when opened, open again after a tab change', () =>
  open('#token=good', {viewport: {width: 1440, height: 900}}, async tab => {
    await unfold(tab);
    await tab.getByRole('link', row(/^Worktrees\b/)).click();
    await tab.getByText('worktree deleted').waitFor();
    await tab.getByText('~/code/deleted-branch-of-the-export-job').waitFor();
    assert.equal(await tab.getByText('chore/remove-the-old-seasonal-banner-for-good').count(), 0);
    await tab.getByText('2 quiet worktrees').click();
    await tab.getByText('chore/remove-the-old-seasonal-banner-for-good').waitFor();
    await unfold(tab);
    await tab.getByRole('link', row(/^Tree\b/)).click();
    await unfold(tab);
    await tab.getByRole('link', row(/^Worktrees\b/)).click();
    await tab.getByText('chore/remove-the-old-seasonal-banner-for-good').waitFor();
  }));

test('Agents and Worktrees link the task and show its title on hover and on focus', () =>
  open('#token=good', {viewport: {width: 1440, height: 900}}, async tab => {
    const title = tab.getByRole('tooltip').filter({hasText: 'Keep the basket'});
    for (const nav of [/^Agents\b/, /^Worktrees\b/]) {
      await unfold(tab);
      await tab.getByRole('link', row(nav)).click();
      const link = tab.getByRole('main').getByRole('link', {name: 'acme/storefront#418'});
      assert.equal(await link.getAttribute('href'), 'https://example.com/acme/storefront/issues/418');
      await link.hover();
      await title.waitFor();
      await tab.mouse.move(0, 0);
      await title.waitFor({state: 'hidden'});
      // By keyboard: a tooltip opens on visible focus only, which a scripted focus() after a click is not.
      await link.focus();
      await tab.keyboard.press('Shift+Tab');
      await tab.keyboard.press('Tab');
      await title.waitFor();
      await link.blur();
      await title.waitFor({state: 'hidden'});
    }
  }));

test('on a phone the task title shows without hover', () =>
  open('#tab=agents&token=good', {viewport: {width: 390, height: 844}, hasTouch: true, isMobile: true}, async tab => {
    const title = () => tab.getByRole('main').getByText('redirects back without a session · working').filter({visible: true}).first();
    await title().waitFor();
    await tab.goto(tab.url().replace(/#.*/, '#worktrees'));
    await title().waitFor();
  }));

test('a row with many tasks shows the newest three and folds the rest', () => {
  const owner = 'agent:studio/storefront/payments-reviewer';
  for (const n of [1, 2, 3, 4, 5]) {
    data.state.tasks[`task:acme/many#${n}`] = {phase: {kind: 'owned', sub: 'working', owner} as never, title: `Extra ${n}`, url: `https://example.com/${n}`, since: new Date(Date.now() - (10 - n) * 1000).toISOString()};
  }
  return open('#tab=agents&token=good', {viewport: {width: 1440, height: 900}}, async tab => {
    const link = (n: number) => tab.getByRole('main').getByRole('link', {name: `acme/many#${n}`});
    await link(5).waitFor();
    assert.equal(await link(1).count(), 0);
    await tab.getByText('2 more').click();
    await link(1).waitFor();
  });
});

test('a tree and a worktrees table show red only for what a person must act on', () =>
  open('#token=good', {}, async tab => {
    const red = () => tab.getByRole('main').locator('.astryx-token[data-color="red"]').allTextContents();
    await unfold(tab);
    await tab.getByRole('link', row(/^Tree\b/)).click();
    await tab.getByRole('tree').getByText('payments-reviewer').waitFor();
    assert.deepEqual(await red(), ['bug']);
    await unfold(tab);
    await tab.getByRole('link', row(/^Worktrees\b/)).click();
    await tab.getByText('worktree deleted').waitFor();
    // The marks are there to be looked at, and none of them is red.
    assert.ok((await tab.getByRole('main').locator('.astryx-token').count()) > 0);
    assert.deepEqual(await red(), []);
  }));

test('#tree and #worktrees are addresses of their own, kept across a reload', () =>
  open('#token=good', {}, async tab => {
    for (const [hash, title] of [['#tree', 'Tree'], ['#worktrees', 'Worktrees']]) {
      await tab.goto(tab.url().replace(/#.*/, hash));
      await tab.reload();
      await tab.getByRole('heading', {level: 1, name: title}).waitFor();
      assert.equal(new URL(tab.url()).hash, hash);
    }
  }));

test('on a phone the worktrees table shows the unsaved work without scrolling', () =>
  open('#tab=worktrees&token=good', {viewport: {width: 390, height: 844}}, async tab => {
    await tab.getByText('fix/418-basket-survives-the-payment-redirect').waitFor();
    const table = tab.getByRole('table').first();
    const heads = await table.getByRole('columnheader').allTextContents();
    assert.deepEqual(heads.slice(0, 3), ['Branch', 'Unpushed', 'Dirty']);
    const seen = await table.evaluate(t => {
      const box = t.parentElement!.getBoundingClientRect();
      return [...t.querySelectorAll('tbody tr:first-child td')].slice(1, 3).map(cell => cell.getBoundingClientRect().right <= Math.min(box.right, innerWidth) + 1);
    });
    assert.deepEqual(seen, [true, true]);
  }));

for (const width of [390, 1440, 2529]) {
  test(`Tree and Worktrees: nothing is cut off or runs over an edge at ${width} px`, () =>
    open('#token=good', {viewport: {width, height: 900}}, async tab => {
      await tab.goto(tab.url().replace(/#.*/, '#tree'));
      await tab.getByText('2 quiet worktrees').click();
      await tab.getByText('1 open task needs an owner').click();
      assert.deepEqual(await overflow(tab), []);
      await tab.goto(tab.url().replace(/#.*/, '#worktrees'));
      await tab.getByText('2 quiet worktrees').click();
      await tab.getByText('chore/remove-the-old-seasonal-banner-for-good').waitFor();
      // A fold slides open (Astryx 0.7.11), and a table in it does not scroll until the slide ends.
      await tab.waitForFunction(() => [...document.querySelectorAll('.astryx-table-scroll-wrapper')].every(box => box.scrollWidth <= box.clientWidth || getComputedStyle(box).overflowX !== 'clip'));
      assert.deepEqual(await overflow(tab), []);
      assert.equal(await tab.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
      // A phone scrolls inside the table; a desktop shows every column.
      if (width > 390) {
        assert.equal(await tab.evaluate(cutTables), 0);
      }
    }));
}
