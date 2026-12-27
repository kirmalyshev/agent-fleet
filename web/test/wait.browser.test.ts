// A hub that keeps the board request until there is news (#1534).
import assert from 'node:assert/strict';
import {after, before, test} from 'node:test';
import {chromium, type Browser, type Page} from 'playwright';
import {fakeHub} from './fakeHub.ts';

let browser: Browser;
before(async () => {
  browser = await chromium.launch();
});
after(() => browser.close());

type Hub = Awaited<ReturnType<typeof fakeHub>>;

async function open(run: (page: Page, hub: Hub) => Promise<void>, {keeps = true} = {}) {
  const hub = await fakeHub(10_000, {}, {keeps});
  const context = await browser.newContext();
  const problems: string[] = [];
  context.on('weberror', error => problems.push(error.error().message));
  try {
    const page = await context.newPage();
    await page.goto(`${hub.url}#tab=inbox&token=good`);
    await page.locator('[data-card="first"]').waitFor();
    await run(page, hub);
    assert.deepEqual(problems, []);
  } finally {
    await context.close();
    hub.close();
  }
}

async function until(isSo: () => boolean, ms = 3000) {
  for (const end = Date.now() + ms; !isSo(); await new Promise(done => setTimeout(done, 20))) assert.ok(Date.now() < end, `not within ${ms} ms: ${isSo}`);
}

const waits = (hub: Hub) => hub.asked.filter(query => query === '?wait=20').length;
const hide = (page: Page, state: 'hidden' | 'visible') =>
  page.evaluate(state => {
    Object.defineProperty(document, 'visibilityState', {configurable: true, get: () => state});
    document.dispatchEvent(new Event('visibilitychange'));
  }, state);

test('a change is on the page at once, one request is kept at a time, and it reads as live', () =>
  open(async (page, hub) => {
    await until(() => waits(hub) === 1);
    await page.getByText('Live', {exact: true}).waitFor();
    // Longer than the poll of a hub that keeps nothing: there is still only the kept request.
    const asked = hub.asked.length;
    await page.waitForTimeout(4000);
    assert.equal(hub.asked.length, asked);
    const changed = Date.now();
    hub.change(items => items.filter(i => i.id !== 'first'));
    await page.locator('[data-card="first"]').waitFor({state: 'detached'});
    assert.ok(Date.now() - changed < 1000, `${Date.now() - changed} ms`);
    await until(() => waits(hub) === 2);
  }));

test('a press is asked about at once, without waiting for more news', () =>
  open(async (page, hub) => {
    await until(() => waits(hub) === 1);
    const before = hub.asked.length;
    await page.getByRole('button', {name: 'Start new'}).click();
    await page.getByRole('textbox', {name: 'What should the fleet do?'}).fill('Invented task');
    await page.getByRole('textbox', {name: 'What should the fleet do?'}).press('Control+Enter');
    await until(() => hub.tasks.length === 1);
    // One as the press leaves and one after its reply, neither of them kept.
    await until(() => hub.asked.slice(before).filter(query => query === '').length >= 2);
    await until(() => hub.asked.at(-1) === '?wait=20');
  }));

test('a hidden page keeps no request, and a visible one does again', () =>
  open(async (page, hub) => {
    await until(() => waits(hub) === 1);
    await hide(page, 'hidden');
    const before = hub.asked.length;
    await until(() => hub.asked.length > before, 6000);
    assert.equal(hub.asked.at(-1), '');
    await hide(page, 'visible');
    await until(() => waits(hub) === 2, 6000);
  }));

test('a hub that is gone while it keeps a request shows at once, and comes back', () =>
  open(async (page, hub) => {
    await until(() => waits(hub) === 1);
    hub.down = true;
    await page.getByText(/^Last update · /).waitFor({timeout: 2000});
    hub.down = false;
    await page.getByText('Live', {exact: true}).waitFor({timeout: 6000});
  }));

test('a hub that keeps nothing is polled as before', () =>
  open(async (page, hub) => {
    await until(() => hub.asked.length >= 2, 6000);
    assert.deepEqual([...new Set(hub.asked)], ['']);
    await page.getByText(/^Live · /).waitFor();
  }, {keeps: false}));
