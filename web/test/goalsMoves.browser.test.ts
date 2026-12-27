// A goal's history, its hand-over and moves, and the tasks put under it or taken off (#2166).
import assert from 'node:assert/strict';
import {beforeEach, test} from 'node:test';
import type {Board} from '../src/board.ts';
import {CHECKOUT, goalPage, noGoal, proposedPage, withGoals, WORDS} from './goalsFixture.ts';
import {COMPUTER, PHONE, fits, goal, goalsHub, until, without} from './goalsHub.ts';

let board: Board = withGoals();
let page = goalPage();
let gift = proposedPage();
const {at} = goalsHub(() => ({board, page, gift}));
beforeEach(() => {
  board = withGoals();
  page = goalPage();
  gift = proposedPage();
});

for (const [name, size] of [['a computer', COMPUTER], ['a phone', PHONE]] as const) {
  test(`the history of a goal, and an older version taken again, on ${name}`, () =>
    at(goal, size, async (tab, sent) => {
      await tab.getByRole('link', {name: 'History', exact: true}).click();
      await tab.getByRole('heading', {name: 'History'}).waitFor();
      await tab.getByText('Changed by checkout-lead, you said yes', {exact: false}).waitFor();
      // Not on the current version, nor on one with the same words.
      assert.equal(await tab.getByRole('button', {name: 'Take this one again'}).count(), 1);
      await fits(tab);
      await tab.getByRole('button', {name: 'Take this one again'}).click();
      await tab.getByText('It becomes version 4. Versions 1 to 3 stay in the history. The lead is told.').waitFor();
      await tab.getByRole('button', {name: 'Make it version 4'}).click();
      await until(tab, () => sent.length === 1);
      assert.deepEqual(without(sent[0]), {do: 'again', goal: CHECKOUT, on: 3, version: 2});
      await tab.getByRole('dialog').waitFor({state: 'hidden'});
    }));
}

for (const [name, size] of [['a computer', COMPUTER], ['a phone', PHONE]] as const) {
  test(`a goal given to another and moved to another project, on ${name}`, () =>
    at(goal, size, async (tab, sent, answer) => {
      await tab.getByRole('button', {name: 'Give to another'}).click();
      await tab.getByRole('heading', {name: 'Who answers for this goal?'}).waitFor();
      await fits(tab);
      // Nobody chosen: the coordinator chooses, and the page says it was asked.
      answer(200, {now: new Date().toISOString(), said: 'coordinator'});
      await tab.getByRole('button', {name: 'Give', exact: true}).click();
      await until(tab, () => sent.length === 1);
      assert.deepEqual(without(sent[0]), {do: 'give', goal: CHECKOUT});
      await tab.getByText('The coordinator was asked').first().waitFor();
      await tab.getByRole('button', {name: 'Give to another'}).click();
      await tab.getByRole('dialog').getByRole('combobox').click();
      await tab.getByRole('option', {name: 'search-lead'}).click();
      await tab.getByRole('button', {name: 'Give', exact: true}).click();
      await until(tab, () => sent.length === 2);
      assert.deepEqual(without(sent[1]), {do: 'give', goal: CHECKOUT, lead: 'agent:studio/acme/search-lead'});
      await tab.getByRole('button', {name: 'Change'}).click();
      await tab.getByRole('menuitem', {name: 'Move to another project'}).click();
      // Nothing is chosen at first, and nothing can be pressed until something is.
      assert.equal(await tab.getByRole('button', {name: 'Move', exact: true}).isDisabled(), true);
      await tab.getByRole('dialog').getByRole('combobox').click();
      await tab.getByRole('option', {name: 'search'}).click();
      await tab.getByRole('button', {name: 'Move', exact: true}).click();
      await until(tab, () => sent.length === 3);
      assert.deepEqual(without(sent[2]), {do: 'move', goal: CHECKOUT, project: 'search'});
    }));
}

for (const [name, size] of [['a computer', COMPUTER], ['a phone', PHONE]] as const) {
  test(`the reached goals of a project, and one opened again, on ${name}`, () =>
    at('goals', size, async (tab, sent) => {
      page = {...goalPage(), phase: 'reached'};
      await tab.getByText('2 goals reached').click();
      await tab.getByRole('link', {name: 'One address form is enough.'}).waitFor();
      await fits(tab);
      await tab.evaluate(to => void (location.hash = to), goal);
      await tab.getByRole('button', {name: 'Reopen'}).click();
      await until(tab, () => sent.length === 1);
      assert.deepEqual(without(sent[0]), {do: 'reopen', goal: CHECKOUT});
    }));
}

test('a history whose goal the hub does not give says so', () =>
  at(goal, COMPUTER, async tab => {
    page = undefined as never;
    await tab.evaluate(to => void (location.hash = to), `${goal}/history`);
    await tab.getByRole('heading', {name: 'No history to show'}).waitFor();
  }, /404/));

for (const [name, size] of [['a computer', COMPUTER], ['a phone', PHONE]] as const) {
  test(`work with no goal put under one, and a task taken off its goal, on ${name}`, () =>
    at('goals', size, async (tab, sent) => {
      await tab.getByRole('link', {name: /Work with no goal: 5 open tasks, 2 in work/}).click();
      await tab.getByRole('heading', {name: 'Work with no goal'}).waitFor();
      await tab.getByText('Update the payment library').waitFor();
      await fits(tab);
      await tab.getByRole('button', {name: 'Put under a goal'}).first().click();
      assert.equal(await tab.getByRole('button', {name: 'Put it there'}).isDisabled(), true);
      await tab.getByRole('dialog').getByRole('combobox').click();
      // A goal of this project comes first.
      await tab.getByRole('option').first().click();
      await tab.getByRole('button', {name: 'Put it there'}).click();
      await until(tab, () => sent.length === 1);
      assert.deepEqual(without(sent[0]), {do: 'task', task: noGoal().tasks[0].id, goal: CHECKOUT});
      await tab.evaluate(to => void (location.hash = to), goal);
      await tab.getByRole('button', {name: 'Goal of “Card field: say what is wrong while it is typed”'}).click();
      await tab.getByRole('menuitem', {name: 'Take it off this goal'}).click();
      await until(tab, () => sent.length === 2);
      assert.deepEqual(without(sent[1]), {do: 'task', task: goalPage().tasks.find(t => t.title.startsWith('Card field'))!.id});
    }));
}

test('a task taken off its goal leaves the focus on the next one', () =>
  at(goal, COMPUTER, async (tab, sent) => {
    const name = 'Goal of “Card field: say what is wrong while it is typed”';
    await tab.getByRole('button', {name}).click();
    await tab.getByRole('menuitem', {name: 'Take it off this goal'}).click();
    await until(tab, () => sent.length === 1);
    page = {...page, tasks: page.tasks.filter(t => !t.title.startsWith('Card field'))};
    await tab.getByRole('button', {name}).waitFor({state: 'detached'});
    await until(tab, () => true);
    assert.match(await tab.evaluate(async () => (await new Promise(done => setTimeout(done, 50)), document.activeElement?.getAttribute('aria-label') ?? document.activeElement?.textContent ?? '')), /^Goal of /);
  }));

for (const [name, size] of [['a computer', COMPUTER], ['a phone', PHONE]] as const) {
  test(`a sent text is moved from its goal to none, and the hub’s words are shown when it will not, on ${name}`, () =>
    at('inbox', size, async (tab, sent, answer) => {
      board = {...board, given: {...board.given!, sent: [{id: 't1', press: 'p1', text: 'People should be able to send things back', since: new Date().toISOString(), state: 'read', goal: {id: CHECKOUT, project: 'storefront', text: WORDS, version: 1, isNew: false}}]}};
      await tab.getByRole('button', {name: 'Move', exact: true}).click();
      await fits(tab);
      assert.equal(await tab.getByRole('dialog').getByRole('button', {name: 'Move', exact: true}).isDisabled(), true);
      await tab.getByRole('dialog').getByRole('combobox').click();
      await tab.getByRole('option', {name: 'No goal'}).click();
      answer(409, {error: 'it is under no goal', now: new Date().toISOString()});
      await tab.getByRole('dialog').getByRole('button', {name: 'Move', exact: true}).click();
      await tab.getByText('it is under no goal', {exact: false}).waitFor();
      assert.deepEqual(without(sent[0]), {do: 'given', given: 't1', to: 'none'});
      answer(200, {now: new Date().toISOString()});
      await tab.getByRole('dialog').getByRole('button', {name: 'Move', exact: true}).click();
      await tab.getByRole('dialog').waitFor({state: 'detached'});
    }, /409/));
}
