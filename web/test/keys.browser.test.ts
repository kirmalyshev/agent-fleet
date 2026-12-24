// The board's keys in a real browser (#1560).
import assert from 'node:assert/strict';
import {after, before, test} from 'node:test';
import {chromium, type Browser, type Page} from 'playwright';
import {fakeHub} from './fakeHub.ts';
import {fleet} from './kanbanFleet.ts';

let browser: Browser;
before(async () => {
  browser = await chromium.launch();
});
after(() => browser.close());

/** A signed-in board; fails on a script error or a policy violation. */
async function open(run: (page: Page, hub: Awaited<ReturnType<typeof fakeHub>>) => Promise<void>, width = 1440) {
  const hub = await fakeHub(600_000, fleet());
  const context = await browser.newContext({viewport: {width, height: 900}, colorScheme: 'dark'});
  const problems: string[] = [];
  context.on('weberror', error => problems.push(error.error().message));
  context.on('console', said => {
    if (/Content Security Policy/.test(said.text())) problems.push(said.text());
  });
  try {
    const page = await context.newPage();
    await page.goto(`${hub.url}#tab=inbox&token=good`);
    await page.locator('[data-card], a[href^="#inbox/"]').first().waitFor();
    await run(page, hub);
    assert.deepEqual(problems, []);
    assert.deepEqual(hub.posts, [], 'no key here answers');
  } finally {
    await context.close();
    hub.close();
  }
}

const heading = (page: Page, name: string) => page.getByRole('heading', {level: 1, name}).waitFor();
const menu = (page: Page) => page.getByRole('combobox', {name: 'Search the board'});
const list = (page: Page) => page.getByRole('dialog', {name: /Keyboard shortcuts/});
const filter = (page: Page) => page.getByRole('textbox', {name: 'Filter'});
const inField = (page: Page) => page.evaluate(() => document.activeElement?.tagName);
/** Picks what `text` finds. */
async function pick(page: Page, text: string) {
  await page.keyboard.press('Control+k');
  await menu(page).fill(text);
  await page.waitForFunction(() => document.activeElement?.getAttribute('aria-activedescendant'));
  await page.keyboard.press('Enter');
  await menu(page).waitFor({state: 'hidden'});
}

test('G then a letter opens each tab, and / goes to its filter', () =>
  open(async page => {
    for (const [letter, name] of [['a', 'Agents'], ['k', 'Kanban'], ['t', 'Tasks'], ['i', 'Inbox']]) {
      await page.keyboard.press('g');
      await page.keyboard.press(letter);
      await heading(page, name);
    }
    await page.keyboard.press('/');
    await page.keyboard.type('gk?');
    await heading(page, 'Inbox');
    assert.equal(await filter(page).inputValue(), 'gk?');
    await page.keyboard.press('Escape');
    assert.equal(await inField(page), 'BODY');
    await page.keyboard.press('g');
    await page.keyboard.press('h');
    await heading(page, 'Hosts');
  }));

test('C is Start new with the focus in its field; where the page is the prompt, C goes to its field (#1535)', () =>
  open(async (page, hub) => {
    const field = page.getByRole('textbox', {name: 'What should the fleet do?'});
    const window = page.getByRole('dialog', {name: 'What should the fleet do?'});
    await page.keyboard.press('g');
    await page.keyboard.press('a');
    await heading(page, 'Agents');
    await page.keyboard.press('c');
    await window.waitFor();
    await page.waitForFunction(() => document.activeElement?.tagName === 'TEXTAREA');
    await page.keyboard.type('gc?');
    assert.equal(await field.inputValue(), 'gc?', 'in the field a key is a letter');
    await page.keyboard.press('Escape');
    await window.waitFor({state: 'detached'});
    await field.waitFor({state: 'detached'});
    await page.keyboard.press('g');
    await page.keyboard.press('i');
    await heading(page, 'Inbox');
    // The last question goes while the window is open: the window stays.
    await page.keyboard.press('c');
    await window.waitFor();
    hub.change(() => []);
    await page.getByText('No questions for you right now.').waitFor();
    assert.equal(await window.count(), 1);
    await page.keyboard.press('Escape');
    await window.waitFor({state: 'detached'});
    await page.locator('body').click({position: {x: 5, y: 500}});
    await page.keyboard.press('c');
    await page.waitForFunction(() => document.activeElement?.tagName === 'TEXTAREA');
    assert.equal(await window.count(), 0);
  }));

test('? lists every key, Esc closes it, and no key moves the board under it', () =>
  open(async page => {
    await page.keyboard.press('?');
    await list(page).waitFor();
    await list(page).getByText('Command menu').waitFor();
    await list(page).getByText('Choose an option').waitFor();
    await page.keyboard.press('g');
    await page.keyboard.press('h');
    await heading(page, 'Inbox');
    await page.keyboard.press('Escape');
    await list(page).waitFor({state: 'hidden'});
  }));

test('the menu opens from anywhere, takes the first result and finds things by name', () =>
  open(async page => {
    await page.keyboard.press('/');
    await page.keyboard.press('Control+k');
    await menu(page).waitFor();
    await page.keyboard.press('Control+k');
    await menu(page).waitFor({state: 'hidden'});
    await pick(page, 'kanb');
    await heading(page, 'Kanban');
    const agent = Object.keys(fleet().agents!)[0].split('/').pop()!;
    await pick(page, agent);
    await heading(page, 'Agents');
    assert.equal(await filter(page).inputValue(), agent);
    await pick(page, 'release notes');
    await heading(page, 'Inbox');
    assert.match(page.url(), /#inbox\/third$/);
    await page.waitForFunction(() => (document.activeElement as HTMLElement).dataset.card === 'third');
    await pick(page, 'light mode');
    await page.waitForFunction(() => localStorage.getItem('agent-fleet-appearance') === 'light');
    await pick(page, 'sign out');
    await page.getByLabel('Hub token').waitFor();
  }));

test('a tab’s tooltip and the filter show their keys, and a phone shows none', async () => {
  await open(async page => {
    await page.getByRole('link', {name: /^Kanban/}).hover();
    await page.getByRole('tooltip').filter({hasText: 'then'}).waitFor();
    assert.equal(await page.locator('[data-filter] kbd').count(), 1);
  });
  await open(async page => {
    await page.locator('a[href^="#inbox/"]').first().waitFor();
    assert.equal(await page.locator('kbd:visible').count(), 0);
  }, 390);
});

test('a terminal keeps every key but the one that leaves it', () =>
  open(async page => {
    // As xterm.js draws itself: a text area inside `.xterm`.
    await page.evaluate(() => {
      const term = document.body.appendChild(document.createElement('div'));
      term.className = 'xterm';
      const field = term.appendChild(document.createElement('textarea'));
      field.addEventListener('keydown', event => (term.dataset.heard = `${term.dataset.heard ?? ''}${event.key} `));
      field.focus();
    });
    for (const key of ['Control+k', 'g', 'Escape', 'Control+Shift+Period']) await page.keyboard.press(key);
    assert.equal(await inField(page), 'BODY');
    const heard = (await page.locator('.xterm').getAttribute('data-heard'))!.split(' ');
    for (const key of ['k', 'g', 'Escape']) assert.ok(heard.includes(key), key);
    assert.ok(!heard.includes('>'), 'the way out does not reach the program');
    assert.equal(await menu(page).isVisible(), false);
  }));
