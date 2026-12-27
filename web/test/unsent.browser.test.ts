// `web/unsent.js`, the phone app's question before it changes hubs (#2724), against the real board.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {test} from 'node:test';
import type {Page} from 'playwright';
import {inbox} from './fakeHub.ts';
import {change, CHECKOUT, closing, goalPage, withGoals} from './goalsFixture.ts';
import {fakeHub} from './harness.ts';

const SCRIPT = readFileSync(new URL('../unsent.js', import.meta.url), 'utf8');
const PHONE = {viewport: {width: 390, height: 844}, hasTouch: true, isMobile: true};

const board = {...withGoals(), inbox: inbox()};
const hub = fakeHub(path => (path === '/board' ? board : path === '/board/goals/goal' ? {...goalPage(), change: change(), closing: closing()} : undefined));

const unsent = (page: Page) => page.evaluate(SCRIPT);
const open = (hash: string, run: (page: Page) => Promise<void>) =>
  hub.open('#tab=inbox&token=good', PHONE, async page => {
    await page.getByText('Which plan should the pricing page show first?').first().waitFor();
    assert.equal(await unsent(page), false, 'a board nobody typed on');
    if (hash) await page.evaluate(to => void (location.hash = to), hash);
    await run(page);
  });

test('the words of Start new are unsent, also after its window closes', () =>
  open('', async page => {
    await page.getByRole('button', {name: 'Start new'}).click();
    await page.getByRole('textbox', {name: 'What should the fleet do?'}).fill('A made-up task');
    assert.equal(await unsent(page), true);
    await page.keyboard.press('Escape');
    await page.getByRole('textbox', {name: 'What should the fleet do?'}).waitFor({state: 'detached'});
    assert.equal(await unsent(page), true, 'held in storage');
  }));

for (const [name, key, kept] of [
  ['a message or an answer being written', 'agent-fleet-inbox-cards', {first: {draft: 'Yearly'}}],
  ['an attached file', 'agent-fleet-inbox-cards', {first: {files: [{key: 'f'}]}}],
  ['an option that waits for its note', 'agent-fleet-inbox-cards', {first: {note: 'Keep them'}}],
  ['a press the hub never confirmed', 'agent-fleet-inbox-presses', {first: {ask: 'first'}}],
] as const)
  test(`${name} is unsent`, () =>
    open('', async page => {
      await page.evaluate(([to, value]) => localStorage.setItem(to, value), [key, JSON.stringify(kept)] as const);
      assert.equal(await unsent(page), true);
    }));

test('what was sent before is not unsent', () =>
  open('', async page => {
    await page.evaluate(() => localStorage.setItem('agent-fleet-inbox-cards', JSON.stringify({first: {draft: ' ', sent: ['done'], isChanging: true}})));
    assert.equal(await unsent(page), false);
  }));

test('a filter is no unsent word', () =>
  open('agents', async page => {
    await page.getByRole('textbox', {name: 'Filter'}).fill('cart');
    assert.equal(await unsent(page), false);
  }));

for (const [press, field] of [['No, keep it…', 'Why not?'], ['Not yet…', 'What is missing?']] as const)
  test(`the words of "${field}" are unsent, also behind Back`, () =>
    open(`goals/${CHECKOUT}`, async page => {
      await page.getByRole('button', {name: press}).click();
      await page.getByLabel(field).fill('Both stores.');
      assert.equal(await unsent(page), true);
      await page.getByRole('button', {name: 'Back', exact: true}).click();
      await page.getByLabel(field).waitFor({state: 'detached'});
      assert.equal(await unsent(page), true);
    }));

test('a page that is no board cannot say', () =>
  open('', async page => {
    await page.evaluate(() => localStorage.setItem('agent-fleet-inbox-cards', '{'));
    assert.equal(await unsent(page), null);
  }));
