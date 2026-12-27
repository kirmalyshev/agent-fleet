// `web/unsent-memory.js`, the phone app's question before it leaves a board (#2724).
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {test} from 'node:test';
import type {Page} from 'playwright';
import {inbox} from './fakeHub.ts';
import {change, CHECKOUT, goalPage, withGoals} from './goalsFixture.ts';
import {fakeHub} from './harness.ts';

const SCRIPT = readFileSync(new URL('../unsent-memory.js', import.meta.url), 'utf8');
const PHONE = {viewport: {width: 390, height: 844}, hasTouch: true, isMobile: true};
const board = {...withGoals(), inbox: inbox()};
const hub = fakeHub(path => (path === '/board' ? board : path === '/board/goals/goal' ? {...goalPage(), change: change()} : undefined));

const inMemory = (page: Page) => page.evaluate(SCRIPT);
const open = (run: (page: Page) => Promise<void>) =>
  hub.open('#tab=inbox&token=good', PHONE, async page => {
    await page.getByText('Which plan should the pricing page show first?').first().waitFor();
    assert.equal(await inMemory(page), false, 'a board nobody typed on');
    await run(page);
  });

test('words the board keeps in storage are not in the page alone', () =>
  open(async page => {
    await page.getByRole('button', {name: 'Start new'}).click();
    await page.getByRole('textbox', {name: 'What should the fleet do?'}).fill('Two lines,\nwith "quotes"');
    assert.equal(await inMemory(page), false);
  }));

test('words the board does not keep are', () =>
  open(async page => {
    await page.evaluate(to => void (location.hash = to), `goals/${CHECKOUT}`);
    await page.getByRole('button', {name: 'No, keep it…'}).click();
    await page.getByLabel('Why not?').fill('Both stores.');
    // Falls away once the board keeps these too.
    assert.equal(await inMemory(page), true);
  }));
