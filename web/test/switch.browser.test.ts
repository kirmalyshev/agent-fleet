// The switch (#1253, brief 7a): `/` is the new page, and an old address opens it too. Both pages
// as built, on one fake hub.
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

test('condition 1: an answer given just before a tab change is in the hub', () =>
  open(async (page, root, hub) => {
    await signIn(page, root);
    await page.getByRole('button', {name: /Yearly first/}).click();
    await page.getByRole('link', {name: /^Resources/}).click();
    await heading(page, 'Resources');
    assert.equal(hub.posts.length, 1);
    assert.ok(hub.item('first').pending);
  }));

test('condition 2: old addresses keep working, and a token never stays in one', () =>
  open(async (page, root) => {
    for (const [address, lands, name] of [
      ['/#tab=inbox&token=good', '#inbox', 'Inbox'],
      ['/#tab=hosts&token=good', '#hosts', 'Hosts'],
      ['/#resources', '#resources', 'Resources'],
      ['/?next#flow', '?next#flow', 'Flow'],
      ['/', '#flow', 'Flow'],
    ]) {
      await page.goto(root + address);
      await heading(page, name);
      assert.equal(at(page), lands, address);
    }
  }));

test('condition 3: the old page has no tab of its own; every old address opens the new one', () =>
  open(async (page, root) => {
    await signIn(page, root);
    for (const [address, lands, name] of [
      ['/?old#tab=inbox', '#inbox', 'Inbox'],
      ['/?old#tab=doorbells', '#doorbells', 'Doorbells'],
      ['/?old#inbox/second', '#inbox/second', 'Inbox'],
      ['/?old', '#inbox', 'Inbox'],
    ]) {
      await page.goto(root + address);
      await heading(page, name);
      assert.equal(at(page), lands, address);
    }
  }));

test('condition 4: signing out in one browser tab signs the other out; one sign-in opens both', () =>
  open(async (page, root, _hub, context) => {
    await signIn(page, root);
    const other = await context.newPage();
    await other.goto(`${root}/#doorbells`);
    await heading(other, 'Doorbells');
    await page.getByRole('button', {name: 'Sign out'}).click();
    await other.getByLabel('Hub token').waitFor();
    await other.getByLabel('Hub token').fill('good');
    await other.getByLabel('Hub token').press('Enter');
    await heading(other, 'Doorbells');
    await heading(page, 'Inbox');
  }));

test('the phone header is one row of 48 px', () =>
  open(async (page, root) => {
    await signIn(page, root);
    assert.equal(Math.round((await page.locator('.astryx-app-shell-header').boundingBox())!.height), 48);
  }, 390));
