// The board's keys in a real browser (#1560).
import assert from 'node:assert/strict';
import {after, before, test} from 'node:test';
import {chromium, type Browser, type Page} from 'playwright';
import {fakeHub} from './fakeHub.ts';
import {fleet} from './kanbanFleet.ts';
import {unfold} from './harness.ts';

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

/** The tab, not only its heading: that is there while the tab's file still comes (#2090). */
const heading = async (page: Page, name: string) => {
  await page.getByRole('heading', {level: 1, name}).waitFor();
  await page.getByText(`Loading ${name}…`).waitFor({state: 'detached'});
};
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
    await page.getByText('Nothing waits for you.').waitFor();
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
    // At once after a dialog closes, before it has given the focus back.
    await page.keyboard.press('Control+k');
    await menu(page).waitFor();
    await page.keyboard.press('Escape');
    await page.keyboard.press('?');
    await list(page).waitFor();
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
    await unfold(page);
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

/** What the mark is on: the card's id, or the item's first words. */
const marked = (page: Page) =>
  page.evaluate(() => {
    const item = document.activeElement as HTMLElement;
    return item.dataset.card ?? (item.style.outline ? item.innerText.split('\n')[0].trim() : null);
  });

test('J, K and the arrows move over the questions, Enter goes to the field, Esc leaves it then the mark', () =>
  open(async (page, hub) => {
    await page.keyboard.press('j');
    assert.equal(await marked(page), 'first');
    await page.keyboard.press('ArrowDown');
    assert.equal(await marked(page), 'second');
    await page.keyboard.press('k');
    await page.keyboard.press('j');
    // A digit right after the move answers nothing: `hub.posts` stays empty.
    await page.keyboard.press('1');
    hub.change(items => void (items[1].ask.context = 'Changed meanwhile.'));
    await page.getByText('Changed meanwhile.').waitFor();
    assert.equal(await marked(page), 'second');
    await page.keyboard.press('Enter');
    assert.equal(await inField(page), 'TEXTAREA');
    await page.keyboard.press('j');
    assert.equal(await inField(page), 'TEXTAREA');
    await page.keyboard.press('Escape');
    assert.equal(await inField(page), 'BODY');
    await page.keyboard.press('j');
    await page.keyboard.press('Escape');
    assert.equal(await marked(page), null);
  }));

test('rows and cards of the other lists are marked, and a changed board keeps the mark on its item', () =>
  open(async (page, hub) => {
    for (const [letter, name] of [['a', 'Agents'], ['t', 'Tasks'], ['k', 'Kanban'], ['r', 'Tree'], ['h', 'Hosts']]) {
      await page.keyboard.press('g');
      await page.keyboard.press(letter);
      await heading(page, name);
      await page.keyboard.press('j');
      const first = await marked(page);
      assert.ok(first, `${name} has a mark`);
      await page.keyboard.press('j');
      assert.notEqual(await marked(page), first, `${name} moves on`);
      await page.keyboard.press('k');
      assert.equal(await marked(page), first, `${name} moves back`);
    }
    await page.keyboard.press('g');
    await page.keyboard.press('a');
    await heading(page, 'Agents');
    await page.keyboard.press('j');
    await page.keyboard.press('j');
    const agent = await marked(page);
    hub.change(items => void (items[0].ask.context = 'Another board.'));
    await page.waitForResponse(response => new URL(response.url()).pathname === '/board' && response.status() === 200);
    await page.waitForTimeout(200);
    assert.equal(await marked(page), agent);
  }));

test('Enter opens what the marked row links to, and the web address inside opens by key', () =>
  open(async page => {
    await page.keyboard.press('g');
    await page.keyboard.press('t');
    await heading(page, 'Tasks');
    for (let i = 0; i < 6 && !(await page.evaluate(() => !!document.activeElement?.closest('tbody tr')?.querySelector('a[href]'))); i++) await page.keyboard.press('j');
    await page.keyboard.press('Enter');
    await page.waitForURL(/#tasks\/task=/);
    await page.getByRole('link', {name: /^Open acme\//}).waitFor();
    // Its web address is a few Tabs on, and opens by Enter too.
    await page.context().route('https://github.com/**', route => route.fulfill({body: 'opened'}));
    const isOut = () => page.evaluate(() => (document.activeElement as HTMLAnchorElement | null)?.href?.startsWith('https://github.com/acme/') ?? false);
    for (let i = 0; i < 30 && !(await isOut()); i++) await page.keyboard.press('Tab');
    const [tab] = await Promise.all([page.context().waitForEvent('page'), page.keyboard.press('Enter')]);
    assert.match(tab.url(), /^https:\/\/github\.com\/acme\//);
  }));

test('a held J goes on down the list', () =>
  open(async page => {
    await page.keyboard.down('j');
    // Down again while down is a repeat.
    await page.keyboard.down('j');
    await page.keyboard.down('j');
    await page.keyboard.up('j');
    assert.equal(await marked(page), 'third');
  }));
