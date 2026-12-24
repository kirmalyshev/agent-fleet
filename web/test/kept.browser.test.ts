// The board an earlier visit kept (#1534), in a real browser.
import assert from 'node:assert/strict';
import {after, before, test} from 'node:test';
import {chromium, type Browser, type BrowserContext, type Page} from 'playwright';
import {fakeHub, inbox} from './fakeHub.ts';

let browser: Browser;
before(async () => {
  browser = await chromium.launch();
});
after(() => browser.close());

type Hub = Awaited<ReturnType<typeof fakeHub>>;

const KEY = 'agent-fleet-board';
const card = (page: Page, id: string) => page.locator(`[data-card="${id}"]`);
const note = (page: Page) => page.getByRole('status').filter({hasText: /^Saved .* ago · updating$/});
const stored = (page: Page) => page.evaluate(key => localStorage.getItem(key), KEY);

/** A signed-in Inbox that has kept its board; `run` gets it with the page closed. */
async function visited(run: (context: BrowserContext, hub: Hub) => Promise<void>, seen?: (page: Page) => Promise<void>) {
  const hub = await fakeHub();
  const context = await browser.newContext({viewport: {width: 1440, height: 900}});
  const problems: string[] = [];
  context.on('weberror', error => problems.push(error.error().message));
  try {
    const page = await context.newPage();
    await page.goto(`${hub.url}#tab=inbox&token=good`);
    await card(page, 'third').waitFor();
    await page.waitForFunction(key => localStorage.getItem(key) !== null, KEY);
    await seen?.(page);
    await page.close();
    await run(context, hub);
    assert.deepEqual(problems, []);
  } finally {
    await context.close();
    hub.close();
  }
}

/** The next page, with its kept board changed before the page reads it. */
async function reopened(context: BrowserContext, hub: Hub, edit?: {page?: string; token?: string; without?: string}, hash = '#inbox') {
  const page = await context.newPage();
  if (edit) {
    await page.addInitScript(
      ([key, {page: id, token, without}]) => {
        const text = localStorage.getItem(key)!;
        const cut = text.indexOf('\n');
        const head = JSON.parse(text.slice(0, cut));
        const board = JSON.parse(text.slice(cut + 1));
        board.inbox = board.inbox.filter((item: {id: string}) => item.id !== without);
        localStorage.setItem(key, `${JSON.stringify({...head, ...(id && {page: id}), ...(token && {token})})}\n${JSON.stringify(board)}`);
      },
      [KEY, edit] as const,
    );
  }
  await page.goto(hub.url + hash);
  return page;
}

test('the next open draws the kept board at once, marked until the hub answers', () =>
  visited(async (context, hub) => {
    const release = hub.holdBoard();
    hub.change(items => items.filter(i => i.id !== 'third'));
    const page = await reopened(context, hub);
    await card(page, 'third').waitFor();
    await note(page).waitFor();
    release();
    await card(page, 'third').waitFor({state: 'detached'});
    assert.equal(await note(page).count(), 0);
  }));

test('a phone’s question screen says it is saved without covering who asked', () =>
  visited(async (context, hub) => {
    hub.holdBoard();
    const page = await reopened(context, hub, undefined, '#inbox/third');
    await page.setViewportSize({width: 390, height: 700});
    await page.locator('[data-question]').waitFor();
    const said = (await note(page).boundingBox())!;
    const who = (await page.getByText('release-notes-and-changelog-writer-implementer').boundingBox())!;
    assert.ok(said.y >= who.y + who.height - 1, `the note at ${said.y} covers the name, which ends at ${who.y + who.height}`);
    assert.equal(await note(page).count(), 1);
  }));

test('a press on a kept card goes to the hub, and its refusal shows', () =>
  visited(async (context, hub) => {
    hub.holdBoard();
    hub.change(() => inbox().map(i => (i.id === 'first' ? {...i, answer: {answer: 'Monthly first', acked: null}} : i)));
    const page = await reopened(context, hub);
    await card(page, 'first').getByRole('button', {name: /Yearly first/}).click();
    await card(page, 'first').getByText('Not saved: This question was answered elsewhere.').waitFor();
    assert.equal(hub.posts.length, 1);
  }));

test('when the hub’s board arrives, the card under the pointer stays there and takes no press at once', () =>
  visited(async (context, hub) => {
    const release = hub.holdBoard();
    // Older than the second and younger than the blocking first: it comes in between the two.
    const since = new Date(Date.parse(hub.item('second').ask.since) - 60_000).toISOString();
    hub.change(items => [...items, {id: 'newer', ask: {...items[1].ask, question: 'Stop the release?', since}}]);
    const page = await reopened(context, hub);
    const option = card(page, 'second').getByRole('button', {name: /Keep them/});
    await option.hover();
    const top = () => card(page, 'second').boundingBox().then(box => box!.y);
    const was = await top();
    // Pressed in the same turn the note goes.
    await page.evaluate(() => {
      new MutationObserver((_, watch) => {
        if (document.querySelector('[role=status]')?.textContent?.includes('updating')) return;
        watch.disconnect();
        [...document.querySelectorAll<HTMLElement>('[data-card="second"] button')].find(b => b.textContent!.includes('Keep them'))!.click();
      }).observe(document.body, {subtree: true, childList: true});
    });
    release();
    await card(page, 'newer').waitFor();
    assert.ok(Math.abs((await top()) - was) < 2, `moved from ${was} to ${await top()}`);
    await page.waitForTimeout(300);
    assert.equal(hub.posts.length, 0);
  }));

test('a kept board drops no draft for a question it does not have', () =>
  visited(
    async (context, hub) => {
      const release = hub.holdBoard();
      const page = await reopened(context, hub, {without: 'third'});
      await card(page, 'first').waitFor();
      release();
      await card(page, 'third').waitFor();
      assert.equal(await card(page, 'third').getByLabel('A note with your pick, or a free answer').inputValue(), 'after the demo');
    },
    page => card(page, 'third').getByLabel('A note with your pick, or a free answer').fill('after the demo'),
  ));

test('a link to a question the kept board does not have goes to it when the hub’s arrives', () =>
  visited(async (context, hub) => {
    const release = hub.holdBoard();
    const page = await reopened(context, hub, {without: 'third'}, '#inbox/third');
    await card(page, 'first').waitFor();
    release();
    await page.waitForFunction(() => (document.activeElement as HTMLElement | null)?.dataset.card === 'third');
  }));

for (const [what, edit] of [['another build of the page', {page: '0000000000000000'}], ['another token', {token: 'old'}]] as const) {
  test(`a board kept by ${what} is thrown away, not drawn`, () =>
    visited(async (context, hub) => {
      const release = hub.holdBoard();
      const page = await reopened(context, hub, edit);
      await page.getByRole('heading', {level: 1, name: 'Inbox'}).waitFor();
      assert.equal(await page.locator('[data-card]').count(), 0);
      assert.equal(await stored(page), null);
      release();
      await card(page, 'first').waitFor();
    }));
}

test('signing out deletes the kept board, in every tab', () =>
  visited(async (context, hub) => {
    const one = await reopened(context, hub);
    const two = await reopened(context, hub);
    await card(one, 'first').waitFor();
    await card(two, 'first').waitFor();
    await one.getByRole('button', {name: 'Sign out'}).click();
    await two.getByLabel('Hub token').waitFor();
    // Leaving a page keeps its board: not once it is signed out.
    await two.reload();
    await two.getByLabel('Hub token').waitFor();
    assert.equal(await stored(one), null);
  }));

test('a refused token deletes the kept board', () =>
  visited(async (context, hub) => {
    hub.refusing = true;
    const page = await reopened(context, hub);
    await page.getByText('The hub refused this token.').first().waitFor();
    assert.equal(await stored(page), null);
  }));
