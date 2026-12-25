// What a person does on the Goals tab, and the pages beside a goal (#2166): the press the hub
// gets, and what a failed, repeated or double one does.
import assert from 'node:assert/strict';
import {beforeEach, test} from 'node:test';
import type {Page, Route} from 'playwright';
import type {Board} from '../src/board.ts';
import {change, CHECKOUT, closing, goalPage, history, noGoal, reached, WORDS, withGoals} from './goalsFixture.ts';
import {fakeHub, overflow} from './harness.ts';

let board: Board = withGoals();
let page = goalPage();
const {open} = fakeHub(path => {
  if (path === '/board') return board;
  if (path === '/board/goals/goal') return page;
  if (path === '/board/goals/history') return history();
  if (path === '/board/goals/none') return noGoal();
  if (path === '/board/goals/reached') return reached();
});
beforeEach(() => {
  board = withGoals();
  page = goalPage();
});

const PHONE = {viewport: {width: 390, height: 844}, hasTouch: true, isMobile: true};
const COMPUTER = {viewport: {width: 1440, height: 900}};
const at = (hash: string, options: typeof COMPUTER, run: (tab: Page, sent: Record<string, unknown>[], answer: (status: number, body: unknown) => void) => Promise<void>, expected?: RegExp) =>
  open('#tab=goals&token=good', options, async tab => {
    const sent: Record<string, unknown>[] = [];
    let reply = {status: 200, json: {now: new Date().toISOString()} as unknown};
    await tab.route('**/board/goals', (route: Route) => {
      sent.push(route.request().postDataJSON() as Record<string, unknown>);
      return route.fulfill(reply);
    });
    await tab.getByText('12 goals').waitFor();
    await tab.evaluate(to => void (location.hash = to), hash);
    await run(tab, sent, (status, json) => void (reply = {status, json}));
  }, expected);
const goal = `goals/${CHECKOUT}`;
const fits = async (tab: Page) => assert.deepEqual(await overflow(tab), []);
const without = ({press, ...rest}: Record<string, unknown>) => (assert.ok(press), rest);
const until = async (tab: Page, is: () => boolean) => {
  for (let i = 0; !is() && i < 100; i++) await tab.waitForTimeout(50);
  assert.ok(is());
};

for (const options of [PHONE, COMPUTER]) {
  const {width} = options.viewport;
  test(`reword at ${width} px: a press that fails says so, and the retry is the same press`, () =>
    at(goal, options, async (tab, sent, answer) => {
      await tab.getByRole('button', {name: 'Change', exact: true}).click();
      await tab.getByRole('menuitem', {name: 'Reword'}).click();
      await tab.getByLabel('Why (you can leave it empty)').fill('Faster');
      answer(500, {error: 'the log is locked'});
      await tab.getByRole('button', {name: 'Save'}).click();
      await tab.getByText('Not saved: the log is locked').waitFor();
      await fits(tab);
      answer(200, {now: new Date().toISOString()});
      await tab.getByRole('button', {name: 'Save'}).click();
      await tab.getByRole('dialog').waitFor({state: 'detached'});
      assert.equal(sent.length, 2);
      assert.equal(sent[0].press, sent[1].press);
      assert.deepEqual(without(sent[1]), {do: 'reword', goal: CHECKOUT, on: 3, text: WORDS, known: page.words.known, why: 'Faster'});
    }, /500/));

  test(`history at ${width} px: the versions, and an older one taken again`, () =>
    at(`${goal}/history`, options, async (tab, sent) => {
      await tab.getByText('Two minutes is what the old shop takes.').waitFor();
      await tab.getByText('Tasks done for it: 6').waitFor();
      await fits(tab);
      await tab.getByRole('button', {name: 'Take this one again'}).click();
      await tab.getByRole('button', {name: 'Make it version 4'}).click();
      await tab.getByRole('dialog').waitFor({state: 'detached'});
      assert.deepEqual(without(sent[0]), {do: 'again', goal: CHECKOUT, on: 3, version: 2});
    }));
}

test('a double press on yes sends one', () => {
  page = {...page, change: change()};
  return at(goal, COMPUTER, async (tab, sent) => {
    await tab.getByRole('button', {name: 'Yes, change the goal'}).dblclick();
    await tab.waitForTimeout(300);
    assert.equal(sent.length, 1);
    assert.deepEqual(without(sent[0]), {do: 'change-yes', goal: CHECKOUT, proposal: 'pp1'});
  });
});

test('no to a change, and not yet to a close, go with the words', () => {
  page = {...page, change: change(), closing: closing()};
  return at(goal, PHONE, async (tab, sent) => {
    await tab.getByRole('button', {name: 'No, keep it…'}).click();
    await tab.getByLabel('Why not?').fill('Both stores.');
    await tab.getByRole('button', {name: 'Send to the lead'}).click();
    await until(tab, () => sent.length === 1);
    await tab.getByRole('button', {name: 'Not yet…'}).click();
    await tab.getByLabel('What is missing?').fill('The fifth country.');
    await tab.getByRole('button', {name: 'Send to the lead'}).last().click();
    await until(tab, () => sent.length === 2);
    assert.deepEqual(sent.map(without), [
      {do: 'change-no', goal: CHECKOUT, proposal: 'pp1', words: 'Both stores.'},
      {do: 'not-yet', goal: CHECKOUT, proposal: 'pc1', words: 'The fifth country.'},
    ]);
    await fits(tab);
  });
});

test('yes to a close names the proposal', () => {
  page = {...page, closing: closing()};
  return at(goal, COMPUTER, async (tab, sent) => {
    await tab.getByText('The size guide opens without a new page').waitFor();
    await tab.getByRole('button', {name: 'Yes, close the goal'}).click();
    await until(tab, () => sent.length === 1);
    assert.deepEqual(without(sent[0]), {do: 'close', goal: CHECKOUT, outcome: 'reached', proposal: 'pc1'});
  });
});

test('give: the coordinator chooses, and the page says it was asked', () =>
  at(goal, COMPUTER, async (tab, sent, answer) => {
    answer(200, {now: new Date().toISOString(), said: 'coordinator'});
    await tab.getByRole('button', {name: 'Give to another'}).click();
    await tab.getByRole('button', {name: 'Give', exact: true}).click();
    await tab.getByText('The coordinator was asked').waitFor();
    assert.deepEqual(without(sent[0]), {do: 'give', goal: CHECKOUT});
  }));

test('give up asks first, and says what stays', () =>
  at(goal, COMPUTER, async (tab, sent) => {
    await tab.getByRole('button', {name: 'Change', exact: true}).click();
    await tab.getByRole('menuitem', {name: 'Give it up'}).click();
    await tab.getByText('5 open tasks stay open and become work with no goal.', {exact: false}).waitFor();
    assert.equal(sent.length, 0);
    await tab.getByRole('button', {name: 'Give it up'}).last().click();
    await until(tab, () => sent.length === 1);
    assert.deepEqual(without(sent[0]), {do: 'close', goal: CHECKOUT, outcome: 'dropped'});
  }));

test('a question is answered where it stands, with the Inbox’s card', () =>
  at(goal, COMPUTER, async tab => {
    await tab.getByRole('button', {name: 'Answer', exact: true}).click();
    await tab.locator('[data-card="q1"]').waitFor();
    assert.match(tab.url(), new RegExp(`#${goal}$`));
  }));

test('work with no goal is put under one', () =>
  at('goals/none/storefront', PHONE, async (tab, sent) => {
    await tab.getByText('2 open tasks.', {exact: false}).waitFor();
    await fits(tab);
    await tab.getByRole('button', {name: 'Put under a goal'}).first().click();
    await tab.getByRole('button', {name: 'Goal: choose one'}).click();
    await tab.getByRole('menuitem', {name: WORDS}).click();
    await tab.getByRole('button', {name: 'Save'}).click();
    await tab.getByRole('dialog').waitFor({state: 'detached'});
    assert.deepEqual(without(sent[0]), {do: 'task', task: 'task:acme/storefront#640', goal: CHECKOUT});
  }));

test('the foot of a project: its work with no goal, and its reached goals, folded', () => {
  const goals = withGoals().goals!;
  board = {...board, goals: {...goals, projects: goals.projects.map(p => (p.name === 'storefront' ? {...p, noGoal: {open: 5, working: 2}, reached: 1} : p))}};
  return at('goals', COMPUTER, async tab => {
    await tab.getByRole('link', {name: /Work with no goal: 5 open tasks, 2 in work/}).waitFor();
    assert.equal(await tab.getByText('One address form is enough.').count(), 0);
    await tab.getByText('1 goal reached').click();
    await tab.getByText('One address form is enough.').waitFor();
    await fits(tab);
  });
});

test('a fleet with no goal yet says what to do', () => {
  board = {...board, goals: {...withGoals().goals!, rows: [], byLead: [], projects: []}};
  return open('#tab=goals&token=good', COMPUTER, async tab => {
    await tab.getByText('No goals yet').waitFor();
    await fits(tab);
  });
});

test('a goal’s page on a phone has Change and no Start new; its lists keep it', () =>
  at(goal, PHONE, async tab => {
    await tab.getByRole('button', {name: 'Change', exact: true}).waitFor();
    assert.equal(await tab.getByRole('button', {name: 'Start new'}).count(), 0);
    await tab.getByRole('link', {name: 'Back to Goals'}).click();
    await tab.getByRole('button', {name: 'Start new'}).waitFor();
  }));

test('an ended goal opens again', () => {
  page = {...page, phase: 'reached'};
  return at(goal, COMPUTER, async (tab, sent) => {
    await tab.getByRole('button', {name: 'Open it again'}).click();
    await until(tab, () => sent.length === 1);
    assert.deepEqual(without(sent[0]), {do: 'reopen', goal: CHECKOUT});
    assert.equal(await tab.getByRole('button', {name: 'Change', exact: true}).count(), 0);
  });
});
