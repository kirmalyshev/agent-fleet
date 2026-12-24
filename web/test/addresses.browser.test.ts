// Old addresses and the one sign-in (#1253): the page as built, on a fake hub.
import assert from 'node:assert/strict';
import {availableParallelism} from 'node:os';
import {after, before, suite, test} from 'node:test';
import {chromium, type Browser, type BrowserContext, type Page} from 'playwright';
import {TABS} from '../src/address.ts';
import {fakeHub} from './fakeHub.ts';
import {fleet} from './kanbanFleet.ts';

let browser: Browser;
before(async () => {
  browser = await chromium.launch();
});
after(() => browser.close());

type Run = (page: Page, root: string, hub: Awaited<ReturnType<typeof fakeHub>>, context: BrowserContext) => Promise<void>;

async function open(run: Run, width = 1440) {
  const hub = await fakeHub(600_000, fleet());
  const context = await browser.newContext({viewport: {width, height: 900}});
  const problems: string[] = [];
  context.on('weberror', error => problems.push(error.error().message));
  try {
    await run(await context.newPage(), new URL(hub.url).origin, hub, context);
    assert.deepEqual(problems, []);
  } finally {
    await context.close();
    hub.close();
  }
}

const at = (page: Page) => {
  const {search, hash} = new URL(page.url());
  return search + hash;
};
const heading = (page: Page, name: string) => page.getByRole('heading', {level: 1, name}).waitFor();
const signIn = async (page: Page, root: string) => {
  await page.goto(`${root}/#token=good`);
  await heading(page, 'Inbox');
};

// Side by side: each test has its own hub and browser context.
suite('addresses', {concurrency: availableParallelism()}, () => {
  test('an answer given just before a tab change is in the hub', () =>
    open(async (page, root, hub) => {
      await signIn(page, root);
      await page.getByRole('button', {name: /Yearly first/}).click();
      await page.getByRole('link', {name: /^Resources/}).click();
      await heading(page, 'Resources');
      assert.equal(hub.posts.length, 1);
      assert.ok(hub.item('first')!.pending);
    }));

  for (const base of ['/', '/?old', '/?new', '/?next']) {
    test(`every old address under ${base} lands on its tab, with a token and without, keeps it, and loads once`, () =>
      open(async (page, root) => {
        let loads = 0;
        let opened = 0;
        page.on('request', request => void (request.isNavigationRequest() && loads++));
        await signIn(page, root);
        for (const tab of TABS) {
          for (const token of ['', '&token=good']) {
            const address = `${base}#tab=${tab}${token}`;
            // From an empty page, so that each address is a load of its own and not a hash change.
            await page.goto('about:blank');
            await page.goto(root + address);
            opened++;
            await heading(page, tab[0].toUpperCase() + tab.slice(1));
            assert.equal(at(page), `${base.slice(1)}#${tab}`, address);
            assert.equal(await page.evaluate(() => localStorage.getItem('agent-fleet-token')), 'good', address);
          }
        }
        // The sign-in was one more.
        assert.equal(loads, opened + 1);
      }));
  }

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
      for (const name of [/^Inbox/, /^Panes/, /^Agents/, /^More/]) assert.ok((await bar.getByRole('link', {name}).boundingBox())!.height >= 44, `${name}`);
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
