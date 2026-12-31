// #1963: the board says that a new version of its page is ready, and Refresh gets it.
import assert from 'node:assert/strict';
import {availableParallelism} from 'node:os';
import {after, before, suite, test} from 'node:test';
import {chromium, type Browser, type Page} from 'playwright';
import {fakeHub} from './fakeHub.ts';
import {still} from './still.ts';

let browser: Browser;
before(async () => (browser = await chromium.launch()));
after(() => browser.close());

async function opened(width: number, run: (page: Page, hub: Awaited<ReturnType<typeof fakeHub>>) => Promise<void>) {
  const hub = await fakeHub();
  hub.page('one');
  const context = await browser.newContext({viewport: {width, height: width < 700 ? 844 : 900}});
  const problems: string[] = [];
  context.on('weberror', error => problems.push(error.error().message));
  try {
    const page = await context.newPage();
    await page.goto(`${hub.url}#tab=inbox&token=good`);
    await page.getByRole('heading', {level: 1, name: 'Inbox'}).waitFor();
    await run(page, hub);
    assert.deepEqual(problems, []);
  } finally {
    await context.close();
    hub.close();
  }
}

const line = (page: Page) => page.locator('[data-new-version]');
const refresh = (page: Page) => line(page).getByRole('button', {name: 'Refresh'});
/** Long enough for the next answer of `/board`, which would bring the news. */
const nextAnswer = (page: Page) => page.waitForResponse(reply => new URL(reply.url()).pathname === '/board', {timeout: 15_000}).then(() => page.waitForTimeout(200));
const field = (page: Page) => page.locator('[data-give-task] textarea, [data-give-task] [contenteditable="true"]').first();
const where = async (page: Page) => (await still(page), (await field(page).boundingBox())!);
const startTyping = async (page: Page) => {
  if (!(await field(page).isVisible())) await page.getByRole('button', {name: 'Start new'}).click();
  await field(page).click();
  await page.keyboard.type('half a task');
};

// Each test has a hub and a browser context of its own, and most of its time is waiting for the
// page's next look at `/board`.
suite('a new version of the page', {concurrency: availableParallelism()}, () => {
  for (const width of [1440, 390]) {
    test(`a changed page is said once, moves no field being typed in, and Refresh keeps the text at ${width} px`, () =>
      opened(width, async (page, hub) => {
        await nextAnswer(page);
        assert.equal(await line(page).count(), 0, 'the same page is no news');
        await startTyping(page);
        const before = await where(page);
        hub.page('two');
        await nextAnswer(page);
        await nextAnswer(page);
        assert.deepEqual(await where(page), before);
        assert.ok(await field(page).evaluate(node => node === document.activeElement), 'the focus stays');
        assert.equal(await page.getByRole('status').filter({hasText: 'A new version is ready'}).count() > 0, true);
        // A computer's side menu shows it at once; a phone, when no field has the focus.
        assert.equal(await line(page).count(), width < 700 ? 0 : 1);
        // Out of the field, and out of its window if it is in one.
        await page.keyboard.press('Escape');
        await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
        await refresh(page).waitFor();
        await still(page);
        if (width < 700) assert.ok((await refresh(page).boundingBox())!.height >= 44);
        await Promise.all([page.waitForEvent('load'), refresh(page).click()]);
        await page.getByRole('heading', {level: 1, name: 'Inbox'}).waitFor();
        await nextAnswer(page);
        assert.equal(await line(page).count(), 0, 'gone after the refresh');
        if (!(await field(page).isVisible())) await page.getByRole('button', {name: 'Start new'}).click();
        assert.match(await field(page).evaluate(node => (node as HTMLTextAreaElement).value ?? node.textContent), /half a task/);
      }));
  }

  test('a hub that names no page gives no notice', () =>
    opened(1440, async (page, hub) => {
      hub.page(null);
      await nextAnswer(page);
      assert.equal(await line(page).count(), 0);
    }));

  test('a refresh that brings the old copy again does not ask a second time', () =>
    opened(1440, async (page, hub) => {
      hub.page('two', 'one');
      await refresh(page).waitFor({timeout: 15_000});
      await Promise.all([page.waitForEvent('load'), refresh(page).click()]);
      await line(page).getByText('still gets the old page').waitFor({timeout: 15_000});
      assert.equal(await refresh(page).count(), 0);
      // Another page after that is news again.
      hub.page('three', 'one');
      await refresh(page).waitFor({timeout: 15_000});
    }));

  test('Refresh waits for an upload', () =>
    opened(1440, async (page, hub) => {
      await startTyping(page);
      await page.locator('input[type=file]').last().setInputFiles({name: 'a.txt', mimeType: 'text/plain', buffer: Buffer.from('a')});
      await page.keyboard.press('Escape');
      hub.page('two');
      await line(page).getByText('a file is still uploading').waitFor({timeout: 15_000});
      assert.ok(await refresh(page).isDisabled());
    }));

  test('Refresh waits while a pane keeps what is typed for its next socket (#2879)', () =>
    opened(1440, async (page, hub) => {
      const seat = {agent: 'agent:studio/acme/coordinator', role: 'root-coordinator', domain: null, host: 'studio', life: 'a', state: 'idle', reason: null};
      await page.route('**/board/panes', route => route.fulfill({json: {panes: [seat]}}));
      let sockets = 0;
      let cut = () => {};
      await page.routeWebSocket(/\/board\/pane\?/, socket => {
        // The first is live and is cut; the ones after it say nothing.
        if (++sockets > 1) return;
        cut = () => void socket.close();
        socket.onMessage(said => JSON.parse(String(said)).type === 'name' && socket.send(JSON.stringify({type: 'named', on: true, known: false})));
        const frame = {type: 'terminal.frame', width: 80, height: 24, bytes: Buffer.from('ready').toString('base64')};
        for (const said of [{type: 'answers'}, {type: 'remembers'}, {type: 'beat', at: 1}, frame]) socket.send(JSON.stringify(said));
      });
      await page.evaluate(() => void (location.hash = 'panes/coordinator'));
      await page.locator('[data-pane]').getByText('ready').waitFor();
      await page.locator('[data-pane]').click();
      hub.page('two');
      await refresh(page).waitFor({timeout: 15_000});
      assert.ok(await refresh(page).isEnabled());
      cut();
      await page.keyboard.type('a');
      await line(page).getByText('Refresh waits: a message is still on its way.').waitFor();
      assert.ok(await refresh(page).isDisabled());
    }));

  test('the filter and the tab are there after a Refresh', () =>
    opened(1440, async (page, hub) => {
      await page.goto(`${hub.url}#tab=agents&token=good`);
      await page.getByRole('textbox', {name: 'Filter'}).fill('cart');
      hub.page('two');
      await refresh(page).click({timeout: 15_000});
      await page.waitForLoadState('load');
      await nextAnswer(page);
      await page.getByRole('heading', {level: 1, name: 'Agents'}).waitFor();
      assert.equal(await page.getByRole('textbox', {name: 'Filter'}).inputValue(), 'cart');
    }));

  test('the news is said once, whatever Refresh waits for', () =>
    opened(1440, async (page, hub) => {
      const said = page.locator('[role="status"]').filter({hasText: 'A new version is ready'});
      hub.page('two');
      await said.waitFor({state: 'attached', timeout: 15_000});
      const words = await said.textContent();
      await startTyping(page);
      await page.locator('input[type=file]').last().setInputFiles({name: 'a.txt', mimeType: 'text/plain', buffer: Buffer.from('a')});
      await page.keyboard.press('Escape');
      await line(page).getByText('a file is still uploading').waitFor();
      assert.equal(await said.textContent(), words);
    }));

  test("a phone's question screen has no line, and the list behind it does", () =>
    opened(390, async (page, hub) => {
      await page.goto(`${hub.url}#inbox/first`);
      const question = page.getByRole('heading', {name: 'Which plan should the pricing page show first?'});
      await question.waitFor();
      await still(page);
      const before = await question.boundingBox();
      hub.page('two');
      await nextAnswer(page);
      await nextAnswer(page);
      assert.equal(await line(page).count(), 0);
      await still(page);
      assert.deepEqual(await question.boundingBox(), before);
      await page.goto(`${hub.url}#inbox`);
      await refresh(page).waitFor();
    }));

  test('a page that was the served one forgets an earlier Refresh', () =>
    opened(1440, async (page, hub) => {
      hub.page('two');
      await Promise.all([page.waitForEvent('load'), refresh(page).click({timeout: 15_000})]);
      await nextAnswer(page);
      // Rolled back, loaded anew by hand, and updated again.
      hub.page('one');
      await page.reload();
      await nextAnswer(page);
      assert.equal(await line(page).count(), 0);
      hub.page('two', 'one');
      await refresh(page).waitFor({timeout: 15_000});
    }));
});
