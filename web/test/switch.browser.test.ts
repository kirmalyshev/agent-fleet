// The switch (#1253, brief 7a): `/` is the new page, the tabs that have not moved are on the old
// one. Both pages as built, on one fake hub.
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
const oldTab = (page: Page, name: string) => page.locator('nav button.on', {hasText: name}).waitFor();
const signIn = async (page: Page, root: string) => {
  await page.goto(`${root}/#token=good`);
  await heading(page, 'Inbox');
};

test('condition 1: an answer given just before leaving for the old page is in the hub', () =>
  open(async (page, root, hub) => {
    await signIn(page, root);
    await page.getByRole('button', {name: /Yearly first/}).click();
    await page.getByRole('link', {name: /^Resources/}).click();
    await oldTab(page, 'Resources');
    assert.equal(hub.posts.length, 1);
    assert.ok(hub.item('first').pending);
  }));

test('condition 2: old addresses keep working, and a token never stays in one', () =>
  open(async (page, root) => {
    await page.goto(`${root}/#tab=inbox&token=good`);
    await heading(page, 'Inbox');
    assert.equal(at(page), '#inbox');
    await page.goto(`${root}/#tab=hosts&token=good`);
    await oldTab(page, 'Hosts');
    assert.equal(at(page), '?old');
    for (const address of ['/#resources', '/#tab=resources', '/?next#resources']) {
      await page.goto(root + address);
      await oldTab(page, 'Resources');
      assert.equal(at(page), '?old', address);
    }
    // A bare address opens the tab shown last, also when that one has not moved.
    await page.goto(`${root}/`);
    await oldTab(page, 'Resources');
    await page.goto(`${root}/#token=good`);
    await oldTab(page, 'Resources');
    assert.equal(at(page), '?old');
  }));

test('condition 3: the old page has no Inbox, Kanban, Agents, Tasks or Findings of its own', () =>
  open(async (page, root) => {
    await signIn(page, root);
    for (const [address, lands, name] of [
      ['/?old#tab=inbox', '#inbox', 'Inbox'],
      ['/?old#kanban', '#kanban', 'Kanban'],
      ['/?old#tab=findings', '#findings', 'Findings'],
      ['/?old#tab=agents', '#agents', 'Agents'],
      ['/?old#tab=tasks', '#tasks', 'Tasks'],
      ['/?old#inbox/second', '#inbox/second', 'Inbox'],
    ]) {
      await page.goto(root + address);
      await heading(page, name);
      assert.equal(at(page), lands, address);
    }
    // Its tab and its "to answer" count lead to the new page too.
    for (const button of ['nav button[data-tab="inbox"]', 'button.stat[data-tab="inbox"]', 'nav button[data-tab="kanban"]', 'nav button[data-tab="findings"]', 'button.stat[data-tab="findings"]', 'nav button[data-tab="agents"]', 'nav button[data-tab="tasks"]']) {
      await page.goto(`${root}/?old#tab=doorbells`);
      await oldTab(page, 'Doorbells');
      await page.locator(button).click();
      await page.waitForURL(url => url.search === '' && /^#(inbox|kanban|agents|tasks|findings)$/.test(url.hash));
    }
    // And a bare old address shows an old tab, though a new one was shown last.
    await page.goto(`${root}/#kanban`);
    await heading(page, 'Kanban');
    await page.goto(`${root}/?old`);
    await oldTab(page, 'Resources');
  }));

test('condition 4: signing out of one page signs the other out, already open; one sign-in opens both', () =>
  open(async (page, root, _hub, context) => {
    await signIn(page, root);
    const old = await context.newPage();
    await old.goto(`${root}/?old#tab=doorbells`);
    await oldTab(old, 'Doorbells');
    await page.getByRole('button', {name: 'Sign out'}).click();
    await old.locator('#tf').waitFor();
    await old.locator('#ti').fill('good');
    await old.locator('#ti').press('Enter');
    await oldTab(old, 'Doorbells');
    await heading(page, 'Inbox');
    await old.locator('#out').click();
    await page.getByLabel('Hub token').waitFor();
  }));

test('the phone header is one row of 48 px', () =>
  open(async (page, root) => {
    await signIn(page, root);
    assert.equal(Math.round((await page.locator('.astryx-app-shell-header').boundingBox())!.height), 48);
  }, 390));
