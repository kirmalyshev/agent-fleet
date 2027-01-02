// Finished tasks older than a day are fetched when something that shows them is opened (#2405).
import assert from 'node:assert/strict';
import {test} from 'node:test';
import type {Page} from 'playwright';
import type {Board} from '../src/board.ts';
import {BOARD, TABLES} from './fixture.ts';
import {fakeHub} from './harness.ts';

const ago = (hours: number) => new Date(Date.now() - hours * 36e5).toISOString();
const open1 = {'task:shop/1': {phase: {kind: 'queued'}, since: ago(1), title: 'still open'}};
const old = {'task:billing/9': {phase: {kind: 'finished', outcome: 'completed'}, since: ago(72), title: 'done on monday'}};
const day = {...TABLES, state: {...BOARD.state, tasks: open1}, task_window: {total: 2, shipped: 1, ended_days: 1}} as unknown as Board;
const week = {...TABLES, state: {...BOARD.state, tasks: {...open1, ...old}}, task_window: {total: 2, shipped: 2}} as unknown as Board;
const {open} = fakeHub((path, query) => (path === '/board' ? (query?.get('ended') === '1d' ? day : week) : undefined));
const wide = {viewport: {width: 1440, height: 900}};
const unreachable = /Failed to load resource|status of 503/;

/** Holds the ask for the 7 days until it is let go, with a refusal when `status` says so. */
async function holdOlder(tab: Page) {
  let answer = (_status: number) => {};
  const held = new Promise<number>(done => (answer = done));
  let status: number | undefined;
  void held.then(s => (status = s));
  await tab.route(url => url.pathname === '/board' && !url.searchParams.has('ended'), async route => {
    await held;
    await (status === 200 ? route.continue() : route.fulfill({status, body: ''}));
  });
  return {answer, mend: () => (status = 200)};
}
const row = (tab: Page) => tab.getByRole('table').getByText('done on monday');
const spinner = (tab: Page) => tab.getByLabel('Fetching older finished tasks');

test('Show ended waits for the older tasks and then shows them', () =>
  open('#tab=tasks&token=good', wide, async tab => {
    await tab.getByRole('table').getByText('still open').waitFor();
    const older = await holdOlder(tab);
    await tab.getByRole('button', {name: 'Show ended'}).click();
    await spinner(tab).waitFor();
    older.answer(200);
    await row(tab).waitFor();
    await spinner(tab).waitFor({state: 'detached'});
  }));

test('a link to an older task never says it is gone before the answer, and a failed ask can be tried again', () =>
  open('#tab=tasks&token=good', wide, async tab => {
    await tab.getByRole('table').getByText('still open').waitFor();
    const older = await holdOlder(tab);
    await tab.goto(new URL('#tasks/task=task%3Abilling%2F9', tab.url()).href);
    await spinner(tab).waitFor();
    assert.equal(await tab.getByText('not on the board any more').count(), 0);
    older.answer(503);
    await tab.getByText('Older finished tasks could not be fetched.').waitFor();
    assert.equal(await tab.getByText('not on the board any more').count(), 0);
    older.mend();
    await tab.getByRole('button', {name: 'Try again'}).click();
    await tab.getByText('done on monday').first().waitFor();
  }, unreachable));

test('the command menu finds an older task once it is opened', () =>
  open('#tab=tasks&token=good', wide, async tab => {
    await tab.getByRole('table').getByText('still open').waitFor();
    const older = tab.waitForResponse(r => new URL(r.url()).pathname === '/board' && !r.url().includes('ended='));
    await tab.keyboard.press('Control+k');
    await older;
    // Typed once they are drawn: a query typed as a new board lands is lost until the next key.
    await tab.waitForTimeout(500);
    await tab.getByRole('combobox', {name: 'Search the board'}).fill('monday');
    await tab.getByRole('option', {name: /done on monday/}).waitFor();
  }));

test('a filter that is reached for gets the names only older tasks have', () =>
  open('#tab=tasks&token=good', wide, async tab => {
    await tab.getByRole('table').getByText('still open').waitFor();
    await tab.getByRole('combobox', {name: 'Project'}).click();
    await tab.getByRole('option', {name: 'billing'}).waitFor();
  }));

// A hub from before ignores `ended` and names no `ended_days`.
let more = 0;
const before = fakeHub((path, query) => {
  if (path !== '/board') return undefined;
  if (!query?.has('ended')) more++;
  return week;
});

test('a hub from before sends the 7 days at once, and nothing is fetched for them', () =>
  before.open('#tab=tasks&token=good', wide, async tab => {
    await tab.getByRole('button', {name: 'Show ended'}).click();
    await row(tab).waitFor();
    assert.equal(more, 0);
  }));
