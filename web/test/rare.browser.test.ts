// What only an act shows is in the late file (#2090): the Cmd+K menu and a picture's viewer. Until it is there a press says so and loses nothing.
import assert from 'node:assert/strict';
import {test} from 'node:test';
import type {Page} from 'playwright';
import {BOARD} from './fixture.ts';
import {fakeHub} from './harness.ts';

let board: object = BOARD;
const {open} = fakeHub(path => (path === '/board' ? board : undefined));
const PNG = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==', 'base64');
const TABS = '**/board/app/*/tabs.js';
const field = (page: Page) => page.getByRole('textbox', {name: 'Search the board'});
const menu = (page: Page) => page.getByRole('combobox', {name: 'Search the board'});

/** The page loaded again, with the late file kept back until the answer is called. */
async function heldBack(page: Page) {
  let come = () => {};
  const held = new Promise<void>(resolve => (come = resolve));
  await page.route(TABS, async route => {
    await held;
    await route.fallback();
  });
  await page.reload({waitUntil: 'domcontentloaded'});
  await page.getByText('Ship the cart?').first().waitFor();
  return () => come();
}

test('keys typed while the menu is on its way are searched for when it comes', () =>
  open('#token=good', {}, async page => {
    const come = await heldBack(page);
    await page.keyboard.press('Control+k');
    await field(page).waitFor();
    await page.getByText('Loading the menu…').waitFor();
    await page.keyboard.type('kanb');
    come();
    await menu(page).waitFor();
    await page.waitForFunction(() => document.querySelector<HTMLInputElement>('input[role=combobox]')?.value === 'kanb');
    await page.keyboard.type('an');
    await page.keyboard.press('Enter');
    await page.getByRole('heading', {level: 1, name: 'Kanban'}).waitFor();
  }));

test('an Enter pressed before the menu is there takes its first result', () =>
  open('#token=good', {}, async page => {
    const come = await heldBack(page);
    await page.keyboard.press('Control+k');
    await field(page).waitFor();
    await page.keyboard.type('kanban');
    await page.keyboard.press('Enter');
    come();
    await page.getByRole('heading', {level: 1, name: 'Kanban'}).waitFor();
  }));

test('a menu that cannot be fetched says so, a second press tries again and the page lives on', () =>
  open('#token=good', {}, async page => {
    let isDown = true;
    await page.route(TABS, route => (isDown ? route.fulfill({status: 500}) : route.fallback()));
    await page.reload();
    await page.getByText('Ship the cart?').first().waitFor();
    await page.keyboard.press('Control+k');
    await page.getByText('The menu did not load. Trying again.').waitFor();
    await page.keyboard.press('Escape');
    await field(page).waitFor({state: 'detached'});
    isDown = false;
    await page.keyboard.press('Control+k');
    await menu(page).waitFor();
  }, /status of 500/));

test('an open page after an update offers Reload for the menu, and reloads nothing by itself', () =>
  open('#token=good', {}, async page => {
    await page.route(TABS, route => route.fulfill({status: 404}));
    await page.route('**/board/app/*/main.js', route => (route.request().method() === 'HEAD' ? route.fulfill({status: 404}) : route.fallback()));
    await page.reload();
    await page.getByText('Ship the cart?').first().waitFor();
    let loads = 0;
    page.on('load', () => loads++);
    await page.keyboard.press('Control+k');
    await page.getByText('The hub serves a newer or older page. Reload to see the menu.').waitFor();
    await page.getByRole('button', {name: 'Reload'}).waitFor();
    await page.clock.runFor(10_000);
    assert.equal(loads, 0);
  }, /status of 404/));

test('a picture opened before its viewer is there says so, and a second press tries again', () => {
  board = {...BOARD, images: {q1: ['cart.png']}};
  return open('#token=good', {}, async page => {
    let isDown = true;
    await page.route('**/asks/q1/images/cart.png', route => route.fulfill({contentType: 'image/png', body: PNG}));
    await page.route(TABS, route => (isDown ? route.fulfill({status: 500}) : route.fallback()));
    await page.reload();
    // The picture lies over its card's button: the press is on the picture, as a person's is.
    const press = page.getByRole('img', {name: 'cart.png'}).first();
    await press.click();
    await page.getByText('The picture did not load. Trying again.').waitFor();
    await page.keyboard.press('Escape');
    await page.getByText('The picture did not load. Trying again.').waitFor({state: 'detached'});
    isDown = false;
    await press.click();
    await page.getByRole('dialog').getByRole('img', {name: 'cart.png'}).waitFor();
    board = BOARD;
  }, /status of 500/);
});
