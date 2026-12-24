// A long list is drawn a screen at a time (#1534). What must go on working when it is.
import assert from 'node:assert/strict';
import {test} from 'node:test';
import type {Page} from 'playwright';
import {fakeHub} from './harness.ts';

const since = '2026-01-01T00:00:00Z';
const tasks = Object.fromEntries(Array.from({length: 200}, (_, i) => [`task:acme/shop#${i}`, {phase: {kind: 'queued'}, title: `Invented task number ${i}`, since, blocked_by: []}]));
const inbox = Array.from({length: 30}, (_, i) => ({id: `q${String(i).padStart(2, '0')}`, ask: {by: 'agent:studio/acme/cart', question: `Ship part ${i}?`, since: new Date(Date.parse(since) + i * 60_000).toISOString()}}));
const maps = Object.fromEntries(['agents', 'asks', 'blockers', 'episodes', 'gates', 'hosts', 'mail', 'resources', 'roles', 'worktrees'].map(name => [name, {}]));
// One repository with its worktrees open in the tree: each has work nobody pushed.
const worktrees = Object.fromEntries(Array.from({length: 120}, (_, i) => [`w${i}`, {state: {host: 'studio', repo: '/work/shop', path: `/work/shop/.worktrees/part-${i}`, branch: `part-${i}`, unpushed: 1}}]));
const board = {state: {...maps, tasks, worktrees}, findings: [], inbox};
let served = board;
const {open} = fakeHub(path => (path === '/board' ? served : undefined));

const rows = (page: Page) => page.locator('[role=main] tbody tr, main tbody tr');
const all = (page: Page, selector: string, count: number) => page.waitForFunction(([s, n]) => document.querySelectorAll(s as string).length === n, [selector, count] as const);
/** The number of matches each time the page's content changed, from the first. */
const watch = (page: Page, selector: string) =>
  page.evaluate(s => {
    const seen: number[] = ((window as unknown as {seen: number[]}).seen = []);
    new MutationObserver(() => {
      const n = document.querySelectorAll(s).length;
      if (n && n !== seen.at(-1)) seen.push(n);
    }).observe(document.body, {subtree: true, childList: true});
  }, selector);
const seen = (page: Page) => page.evaluate(() => (window as unknown as {seen: number[]}).seen);
const scrolled = (page: Page) =>
  page.evaluate(() => Math.max(...[...document.querySelectorAll('*')].map(node => node.scrollTop)));
const scrollDown = async (page: Page) => {
  await rows(page).nth(150).scrollIntoViewIfNeeded();
  const at = await scrolled(page);
  assert.ok(at > 1000, `scrolled to ${at}`);
  // The page keeps the place with the scroll event, a frame later.
  await page.waitForFunction(at => sessionStorage.getItem('agent-fleet-token-scroll')?.includes(`"tasks":${at}`), at);
  return at;
};

for (const [tab, selector, total] of [['tasks', 'tbody tr', 200], ['inbox', '[data-card]', 30], ['tree', '[role=treeitem] [data-node^="w:"]', 120]] as const) {
  test(`the ${tab} tab draws a screenful first, then all of them`, () =>
    open('#tab=findings&token=good', {}, async page => {
      await page.getByRole('heading', {level: 1, name: 'Findings'}).waitFor();
      await page.getByText(/^Live · /).waitFor();
      await watch(page, selector);
      await page.evaluate(hash => void (location.hash = hash), tab);
      await all(page, selector, total);
      const [first] = await seen(page);
      assert.ok(first < total / 4, `${first} were drawn at once`);
    }));
}

test('a long tab comes back scrolled where it was, after another tab and after a reload', () =>
  open('#tab=tasks&token=good', {}, async page => {
    await all(page, 'tbody tr', 200);
    const at = await scrollDown(page);
    await page.evaluate(() => void (location.hash = '#findings'));
    await page.getByRole('heading', {level: 1, name: 'Findings'}).waitFor();
    await page.evaluate(() => void (location.hash = '#tasks'));
    await all(page, 'tbody tr', 200);
    assert.equal(await scrolled(page), at);
    await page.reload();
    await all(page, 'tbody tr', 200);
    assert.equal(await scrolled(page), at);
  }));

test('a link to a question far down goes to it', () =>
  open('#tab=inbox&token=good', {}, async page => {
    await all(page, '[data-card]', 30);
    await page.evaluate(() => void (location.hash = '#findings'));
    await page.getByRole('heading', {level: 1, name: 'Findings'}).waitFor();
    await page.evaluate(() => void (location.hash = '#inbox/q25'));
    await page.waitForFunction(() => (document.activeElement as HTMLElement | null)?.dataset.card === 'q25');
  }));

test('a question that arrives above takes no card off the page, even for a moment', async () => {
  served = {...board, inbox: inbox.slice(1, 5)};
  try {
    await open('#tab=inbox&token=good', {}, async page => {
      await all(page, '[data-card]', 4);
      const field = page.locator('[data-card="q04"] textarea');
      await field.focus();
      served = {...board, inbox: inbox.slice(0, 5)};
      await all(page, '[data-card]', 5);
      assert.ok(await field.evaluate(node => node === document.activeElement), 'the field lost the focus');
    });
  } finally {
    served = board;
  }
});
