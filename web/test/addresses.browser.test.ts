// Old addresses and the one sign-in (#1253): the page as built, on a fake hub.
import assert from 'node:assert/strict';
import {after, before, test} from 'node:test';
import {chromium, type Browser, type BrowserContext, type Page} from 'playwright';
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

test('an answer given just before a tab change is in the hub', () =>
  open(async (page, root, hub) => {
    await signIn(page, root);
    await page.getByRole('button', {name: /Yearly first/}).click();
    await page.getByRole('link', {name: /^Resources/}).click();
    await heading(page, 'Resources');
    assert.equal(hub.posts.length, 1);
    assert.ok(hub.item('first')!.pending);
  }));

test('an address from before the new design opens its tab, and a token never stays in one', () =>
  open(async (page, root) => {
    for (const [address, lands, name] of [
      ['/#tab=inbox&token=good', '#inbox', 'Inbox'],
      ['/#tree', '#tree', 'Tree'],
      ['/?next#kanban', '?next#kanban', 'Kanban'],
      ['/?old#tab=hosts&token=good', '?old#hosts', 'Hosts'],
      // A bare address opens the tab shown last.
      ['/?old', '?old#hosts', 'Hosts'],
    ]) {
      await page.goto(root + address);
      await heading(page, name);
      assert.equal(at(page), lands, address);
    }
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

test('the phone header is one row of 48 px', () =>
  open(async (page, root) => {
    await signIn(page, root);
    assert.equal(Math.round((await page.locator('.astryx-app-shell-header').boundingBox())!.height), 48);
  }, 390));
