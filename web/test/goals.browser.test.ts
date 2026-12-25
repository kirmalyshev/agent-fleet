// The Goals tab: the two lists and one goal, at a computer's and a phone's width (#2166).
import assert from 'node:assert/strict';
import {beforeEach, test} from 'node:test';
import type {Page} from 'playwright';
import type {Board} from '../src/board.ts';
import {BOARD} from './fixture.ts';
import {CHECKOUT, goalPage, WORDS, withGoals} from './goalsFixture.ts';
import {fakeHub, overflow, widen} from './harness.ts';

let board: Board = withGoals();
let page: unknown = goalPage();
const {open} = fakeHub((path, query) => {
  if (path === '/board') return board;
  if (path === '/board/goals/goal') return query?.get('id') === CHECKOUT ? page : undefined;
});
beforeEach(() => {
  board = withGoals();
  page = goalPage();
});

const PHONE = {viewport: {width: 390, height: 844}, hasTouch: true, isMobile: true};
const COMPUTER = {viewport: {width: 1440, height: 900}};
const WIDTHS = [PHONE, COMPUTER];

const fits = async (tab: Page) => {
  assert.deepEqual(await overflow(tab), []);
  assert.equal(await tab.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
};
/** Presses that are lower than a finger needs. */
const small = (tab: Page) =>
  tab.evaluate(() =>
    [...document.querySelectorAll<HTMLElement>('[role=main] a, [role=main] button, [role=main] [role=radio]')]
      .map(node => ({node, box: node.getBoundingClientRect()}))
      // A list's row is pressed by the row, which is taller than the link inside it.
      .filter(({node, box}) => box.height > 0 && box.height < 43 && !node.closest('li') && !/opens in new tab/.test(node.textContent ?? ''))
      .map(({node}) => node.outerHTML.slice(0, 120)),
  );

for (const options of WIDTHS) {
  const {width} = options.viewport;
  test(`by project and by lead at ${width} px: every goal, its lead and what is wrong`, () =>
    open('#tab=goals&token=good', options, async tab => {
      await widen(tab);
      await tab.getByText('8 goals, 5 things wait for you, 1 does not move, nobody answers for 2.').waitFor();
      for (const words of [WORDS, 'works to version 2, version 3 is current', 'Nobody yet', 'Gone for 6h', '4 tasks not looked at since version 2']) await tab.getByText(words).first().waitFor();
      await fits(tab);
      await tab.getByRole('radio', {name: 'By lead'}).click();
      await tab.getByText('No goal, started 3h ago').waitFor();
      assert.match(tab.url(), /#goals\/leads$/);
      await fits(tab);
      if (width === 390) assert.deepEqual(await small(tab), []);
    }));

  test(`one goal at ${width} px: what waits, the lead, the tasks, and Back to its row`, () =>
    open('#tab=goals&token=good', options, async tab => {
      await widen(tab);
      await tab.getByRole('link', {name: new RegExp(WORDS)}).click();
      await tab.getByRole('heading', {level: 1, name: WORDS}).waitFor();
      await tab.waitForFunction(() => document.activeElement?.textContent?.startsWith('A customer can pay'));
      for (const words of ['Waits for you 2', 'What should the order button say?', 'Look at PR #221: Check addresses in Ireland', 'Works to version 2. Version 3 is current.', 'New in version 3: “two minutes” is now “a minute”.', 'Waits for others', 'Struck out: does not count']) {
        await tab.getByText(words).first().waitFor();
      }
      // Five of a group, and the done ones folded.
      assert.equal(await tab.getByText('Measure step 6 of').count(), 0);
      await tab.getByText('2 more').click();
      await tab.getByText('Measure step 7 of an order on a phone').waitFor();
      await tab.getByText('Done 9').click();
      await tab.getByText('Done part 9 of the checkout').waitFor();
      await tab.getByRole('button', {name: 'Show 1 agent'}).click();
      await tab.getByText('order-button-words').waitFor();
      await fits(tab);
      await tab.goBack();
      await tab.waitForFunction(words => document.activeElement?.closest('li, tr, a')?.textContent?.includes(words), WORDS);
    }));

  test(`a goal with only what a hub must send draws no empty block at ${width} px`, () => {
    const {id, project, phase, words, versions, counts} = goalPage();
    page = {id, project, phase, words, versions, waits: 0, counts, tasks: [], asks: [], forYou: [], others: [], decisions: [], decisionsAll: 0};
    return open(`#goals/${CHECKOUT}`, {...options, storageState: {cookies: [], origins: []}}, async tab => {
      await tab.getByLabel('Token').fill('good');
      await tab.keyboard.press('Enter');
      await tab.getByText('Nobody answers for this goal yet').waitFor();
      for (const absent of ['Waits for you 0', 'Waits for others', 'Has not confirmed']) assert.equal(await tab.getByText(absent).count(), 0);
      await fits(tab);
    });
  });
}

test('a goal the hub does not give says so and keeps asking', () =>
  open('#tab=goals&token=good', COMPUTER, async tab => {
    await tab.getByText('8 goals').waitFor();
    await tab.evaluate(() => void (location.hash = 'goals/goal:not-there'));
    await tab.getByText('The hub did not give this goal. Asking again.', {exact: true}).waitFor();
  }, /404/));

test('the side bar has Goals only for a hub that sends goals', async () => {
  await open('#tab=inbox&token=good', COMPUTER, async tab => {
    await tab.getByRole('link', {name: /^Goals\b/}).waitFor();
  });
  board = BOARD;
  await open('#tab=goals&token=good', COMPUTER, async tab => {
    await tab.getByText('This hub sends no goals').waitFor();
    assert.equal(await tab.getByRole('link', {name: /^Goals\b/}).count(), 0);
  });
});
