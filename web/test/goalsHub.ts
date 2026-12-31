// The fake hub and the helpers of the Goals tab's press tests (goalsPresses, goalsMoves and
// goalsInbox): three files, so WebKit's job runs them side by side (#1563).
import assert from 'node:assert/strict';
import type {Page, Route} from 'playwright';
import type {Board} from '../src/board.ts';
import {byLeads, CHECKOUT, decisions, GIFT_ID, goalPage, history, noGoal, proposedPage, reached} from './goalsFixture.ts';
import {fakeHub, overflow} from './harness.ts';

export const PHONE = {viewport: {width: 390, height: 844}, hasTouch: true, isMobile: true};
export const COMPUTER = {viewport: {width: 1440, height: 900}};

/** A hub that answers from what `now` holds at that moment, as a test changes it. */
export function goalsHub(now: () => {board: Board; page: ReturnType<typeof goalPage>; gift: ReturnType<typeof proposedPage>}) {
  const {open} = fakeHub((path, query) => {
    if (path === '/board') return now().board;
    if (path === '/board/goals/history') return history();
    if (path === '/board/goals/reached') return reached();
    if (path === '/board/goals/none') return noGoal();
    if (path === '/board/goals/decisions') return query?.get('who') === 'leads' ? byLeads() : decisions();
    if (path === '/board/goals/goal') return query?.get('id') === GIFT_ID ? now().gift : now().page;
  });
  const at = (hash: string, options: typeof COMPUTER, run: (tab: Page, sent: Record<string, unknown>[], answer: (status: number, body: unknown) => void) => Promise<void>, expected?: RegExp) =>
    open('#tab=goals&token=good', options, async tab => {
      const sent: Record<string, unknown>[] = [];
      let reply = {status: 200, json: {now: new Date().toISOString()} as unknown};
      await tab.route('**/board/goals', (route: Route) => {
        sent.push(route.request().postDataJSON() as Record<string, unknown>);
        return route.fulfill(reply);
      });
      await tab.getByText('12 goals: 6 move, 4 wait for you, 2 stuck.').waitFor();
      await tab.evaluate(to => void (location.hash = to), hash);
      await run(tab, sent, (status, json) => void (reply = {status, json}));
    }, expected);
  return {open, at};
}
export const goal = `goals/${CHECKOUT}`;
export const fits = async (tab: Page) => assert.deepEqual(await overflow(tab), []);
export const without = ({press, ...rest}: Record<string, unknown>) => (assert.ok(press), rest);
export const until = async (tab: Page, is: () => boolean) => {
  for (let i = 0; !is() && i < 100; i++) await tab.waitForTimeout(50);
  assert.ok(is());
};
