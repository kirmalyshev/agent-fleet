// Old addresses and the one sign-in (#1253). Each old address on a load of its own: `oldAddresses.ts`.
import assert from 'node:assert/strict';
import {availableParallelism} from 'node:os';
import {suite, test} from 'node:test';
import {at, heading, open, signIn} from './addresses.ts';
import {unfold} from './harness.ts';

// Side by side: each test has its own hub and browser context.
suite('addresses', {concurrency: availableParallelism()}, () => {
  test('an answer given just before a tab change is in the hub', () =>
    open(async (page, root, hub) => {
      await signIn(page, root);
      await page.getByRole('button', {name: /Yearly first/}).click();
      await unfold(page);
      await page.getByRole('link', {name: /^Resources/}).click();
      await heading(page, 'Resources');
      assert.equal(hub.posts.length, 1);
      assert.ok(hub.item('first')!.pending);
    }));

  test('a bare address opens the tab shown last', () =>
    open(async (page, root) => {
      await signIn(page, root);
      await page.goto(`${root}/#more`);
      await heading(page, 'More');
      for (const address of ['/', '/?old', '/?new']) {
        await page.goto('about:blank');
        await page.goto(root + address);
        await heading(page, 'More');
        assert.equal(at(page), `${address.slice(1)}#more`);
      }
    }));

  test('an address changed before the page has drawn is not lost', () =>
    open(async (page, root) => {
      // Runs after the page's script has read the address, and before its first draw.
      await page.addInitScript(() => addEventListener('DOMContentLoaded', () => (location.hash = '#tree')));
      await page.goto(`${root}/#token=good`);
      await heading(page, 'Tree');
      assert.equal(at(page), '#tree');
    }));

  test('an old address typed into an open page keeps the filter', () =>
    open(async (page, root) => {
      await signIn(page, root);
      await page.goto(`${root}/#findings`);
      await page.getByRole('textbox', {name: 'Filter'}).fill('cart');
      await page.evaluate(() => void (location.hash = '#tab=tree'));
      await heading(page, 'Tree');
      await page.evaluate(() => void (location.hash = '#tab=findings'));
      await heading(page, 'Findings');
      assert.equal(await page.getByRole('textbox', {name: 'Filter'}).inputValue(), 'cart');
    }));

  test('signing out in one browser tab signs the others out, and one sign-in opens them all', () =>
    open(async (page, root, _hub, context) => {
      await signIn(page, root);
      const other = await context.newPage();
      await other.goto(`${root}/#kanban`);
      await heading(other, 'Kanban');
      await page.getByRole('button', {name: 'Sign out'}).click();
      await other.getByLabel('Hub token').waitFor();
      await other.getByLabel('Hub token').fill('good');
      await other.getByLabel('Hub token').press('Enter');
      await heading(other, 'Kanban');
      await heading(page, 'Inbox');
    }));

  test('on a phone the tabs are at the bottom, More lists the rest, and Back returns', () =>
    open(async (page, root) => {
      await signIn(page, root);
      assert.equal(await page.locator('.astryx-app-shell-header').count(), 0);
      const bar = page.getByRole('navigation', {name: 'Views'});
      const box = (await bar.boundingBox())!;
      assert.equal(Math.round(box.y + box.height), 900);
      for (const name of [/^Inbox/, /^Goals/, /^Coordinator/, /^Panes/, /^More/]) assert.ok((await bar.getByRole('link', {name}).boundingBox())!.height >= 44, `${name}`);
      // The content ends where the bar begins.
      const main = (await page.locator('.astryx-layout-content .astryx-layout-content').boundingBox())!;
      assert.ok(main.y + main.height <= box.y + 1, `the content ends at ${main.y + main.height}, the bar begins at ${box.y}`);
      const toggle = page.getByRole('button', {name: /^Switch to/});
      assert.ok((await toggle.boundingBox())!.height >= 44);
      await bar.getByRole('link', {name: /^More/}).click();
      await heading(page, 'More');
      for (const tab of ['Kanban', 'Tasks', 'Tree', 'Worktrees', 'Findings', 'Hosts', 'Resources', 'Flow', 'Doorbells']) {
        assert.equal(await page.getByRole('link', {name: new RegExp(`^${tab}`)}).count(), 1, tab);
      }
      await unfold(page);
      await page.getByRole('link', {name: /^Kanban/}).click();
      await heading(page, 'Kanban');
      // A tab of More's keeps More chosen.
      assert.equal(await bar.getByRole('link', {name: /^More/}).getAttribute('aria-current'), 'true');
      await page.goBack();
      await heading(page, 'More');
      await page.getByRole('button', {name: 'Sign out'}).click();
      await page.getByLabel('Hub token').waitFor();
    }, 390));

  test('at a computer there is no bar at the bottom', () =>
    open(async (page, root) => {
      await signIn(page, root);
      assert.equal(await page.getByRole('navigation', {name: 'Views'}).count(), 0);
      assert.equal(await page.getByRole('link', {name: /^More/}).count(), 0);
    }));
});
