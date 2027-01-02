// The talk with the lead on a goal's page (#2918): who gets the words, what both said, the press.
import assert from 'node:assert/strict';
import {test} from 'node:test';
import type {Route} from 'playwright';
import type {Talk} from '../src/say.ts';
import {goalPage, goalTalk, withGoals} from './goalsFixture.ts';
import {COMPUTER, PHONE, fits, goal, until, without} from './goalsHub.ts';
import {fakeHub} from './harness.ts';

const board = withGoals();
let talk: Talk = goalTalk(false);
const {open} = fakeHub(path => {
  if (path === '/board') return board;
  if (path === '/board/goals/goal') return goalPage();
  if (path === '/board/say') return talk;
});

for (const options of [PHONE, COMPUTER]) {
  const {width} = options.viewport;
  test(`at ${width} px the talk reads oldest first, and the words go to the goal's lead`, () => {
    talk = goalTalk(true);
    return open('#tab=goals&token=good', options, async tab => {
      const sent: Record<string, unknown>[] = [];
      await tab.route('**/board/say', (route: Route) => {
        if (route.request().method() !== 'POST') return route.fallback();
        sent.push(route.request().postDataJSON() as Record<string, unknown>);
        return route.fulfill({json: {to: talk.to, duplicate: false}});
      });
      await tab.getByText('12 goals: 6 move, 4 wait for you, 2 stuck.').waitFor();
      await tab.evaluate(to => void (location.hash = to), goal);
      const box = tab.locator('[data-goal-talk]');
      await box.getByText('Goes to checkout-lead, the lead. Its answer comes here.').waitFor();
      const said = await box.locator('[data-lead-said], [data-said]').allInnerTexts();
      assert.equal(said.length, 4);
      assert.match(said[0]!, /one page now/);
      assert.match(said[1]!, /pay by invoice[\s\S]*read/);
      assert.match(said[3]!, /order button/);
      await box.getByRole('textbox', {name: 'Write to checkout-lead'}).fill('Thank you, go on.');
      await box.getByRole('button', {name: 'Send'}).click();
      await until(tab, () => sent.length === 1);
      assert.deepEqual(without(sent[0]!), {goal: goalPage().id, text: 'Thank you, go on.'});
      await fits(tab);
    });
  });
}

test('with no lead at work the page says before Send that the coordinator gets the words', () => {
  talk = {...goalTalk(false), to: {agent: 'agent:studio/acme/coordinator', as: 'coordinator'}, older: true};
  return open('#tab=goals&token=good', COMPUTER, async tab => {
    await tab.getByText('12 goals: 6 move, 4 wait for you, 2 stuck.').waitFor();
    await tab.evaluate(to => void (location.hash = to), goal);
    const box = tab.locator('[data-goal-talk]');
    await box.getByText(/^Goes to the coordinator, as nobody else leads this goal now\./).waitFor();
    await box.getByText('Older words are not shown here.').waitFor();
  });
});
