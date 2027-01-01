// "In order" on the Goals tab (#2576): what it draws at a computer's and a phone's width, what an
// arrow sends, and where the focus is after the row moved.
import assert from 'node:assert/strict';
import {beforeEach, test} from 'node:test';
import type {Page} from 'playwright';
import type {Board} from '../src/board.ts';
import type {OrderedGoal} from '../src/goals.ts';
import {agent, withGoals} from './goalsFixture.ts';
import {COMPUTER, PHONE, fits, goalsHub, until, without} from './goalsHub.ts';

const task = (n: number, title: string, kind: 'todo' | 'working' | 'blocked' = 'todo') => ({id: `task:shop/bakery#${n}`, kind, title, since: new Date().toISOString()});
const goals = (): OrderedGoal[] => [
  {
    id: 'goal:bread', project: 'bakery', text: 'Customers order bread online and pick it up the same day.', lead: {agent: agent('shop-lead')}, person: true, down: true,
    begun: [{...task(20, 'Take card payments', 'working'), agents: [{agent: agent('payments'), does: 'has the task'}]}, {...task(21, 'Print the labels', 'blocked'), why: 'waits for the printer'}],
    free: [{...task(1, 'Count the receipts'), person: true}, task(2, 'Save late payments'), task(3, 'Check sold-out breads'), task(4, 'Send the oven slots'), task(5, 'List the pickup code'), task(6, 'Show the opening hours')],
    next: agent('shop-lead'),
  },
  {id: 'goal:ovens', project: 'bakery', text: 'The ovens are planned from the orders, not by hand.', lead: {agent: agent('ovens-lead')}, up: true, begun: [], free: [task(7, 'Count late payments')], next: agent('ovens-lead')},
];
const ordered = (list = goals(), writes = false): Board => {
  const board = withGoals();
  return {...board, goals: {...board.goals!, inOrder: {goals: list}, ...(writes && {writes: true as const})}};
};
let board = ordered();
const {at} = goalsHub(() => ({board, page: undefined as never, gift: undefined as never}));
beforeEach(() => {
  board = ordered();
});

const titles = (tab: Page) => tab.getByRole('list', {name: 'Not started, Customers'}).getByRole('listitem').evaluateAll(rows => rows.map(row => row.querySelector('a')!.textContent));
const swapped = () => {
  const list = goals();
  const free = list[0]!.free;
  [free[0], free[1]] = [free[1]!, free[0]!];
  return ordered(list);
};
const focused = (tab: Page) => tab.evaluate(() => document.activeElement?.getAttribute('aria-label') ?? document.activeElement?.textContent ?? '');

test('a computer: every goal in the order, its free rows, and whose next one is', () =>
  at('goals/order', COMPUTER, async tab => {
    await tab.getByText('12 goals: 6 move, 4 wait for you, 2 stuck.').waitFor();
    for (const words of ['Count the receipts', 'next for shop-lead', 'next for ovens-lead', '1 under way, 1 blocked', '1 more']) await tab.getByText(words).first().waitFor();
    assert.equal(await tab.getByText('Show the opening hours').count(), 0);
    assert.equal(await tab.getByText('waits for the printer').count(), 0);
    await tab.getByText('1 under way, 1 blocked').click();
    await tab.getByText('waits for the printer').waitFor();
    await tab.getByText('1 more').click();
    await tab.getByText('Show the opening hours').waitFor();
    assert.equal(await tab.getByRole('img', {name: 'placed by you'}).count(), 2);
    await fits(tab);
    // No arrow leads out of the list.
    assert.equal(await tab.getByRole('button', {name: 'Move Count the receipts up'}).count(), 0);
    assert.equal(await tab.getByRole('button', {name: 'Move Count late payments down'}).count(), 0);
  }));

test('an arrow names the row it goes past, and the focus stays with the row that moved', () =>
  at('goals/order', COMPUTER, async (tab, sent) => {
    const down = tab.getByRole('button', {name: 'Move Count the receipts down'});
    await down.focus();
    board = swapped();
    await tab.keyboard.press('Enter');
    await until(tab, () => sent.length === 1);
    assert.deepEqual(without(sent[0]!), {do: 'place', task: 'task:shop/bakery#1', past: 'task:shop/bakery#2'});
    await tab.clock.runFor(4000);
    await tab.getByRole('button', {name: 'Move Count the receipts up'}).waitFor();
    assert.deepEqual((await titles(tab)).slice(0, 2), ['Save late payments', 'Count the receipts']);
    await tab.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === 'Move Count the receipts down');
    // To the top again: that row has no up, so the focus goes to its down.
    board = ordered();
    await tab.getByRole('button', {name: 'Move Count the receipts up'}).focus();
    await tab.keyboard.press('Enter');
    await until(tab, () => sent.length === 2);
    assert.deepEqual(without(sent[1]!), {do: 'place', task: 'task:shop/bakery#1', up: true, past: 'task:shop/bakery#2'});
    await tab.clock.runFor(4000);
    await tab.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === 'Move Count the receipts down');
    assert.equal(await focused(tab), 'Move Count the receipts down');
  }));

test('while a press is on its way the arrows say so, and the focus stays where the person went', () =>
  at('goals/order', COMPUTER, async (tab, sent) => {
    const down = tab.getByRole('button', {name: 'Move Count the receipts down'});
    await down.focus();
    await tab.keyboard.press('Enter');
    await until(tab, () => sent.length === 1);
    assert.equal(await down.getAttribute('aria-disabled'), 'true');
    const filter = tab.getByPlaceholder('Filter');
    await filter.focus();
    board = swapped();
    await tab.clock.runFor(4000);
    await tab.waitForFunction(() => document.querySelector('[role="listitem"] a')?.textContent === 'Save late payments');
    await tab.clock.runFor(100);
    assert.equal(await filter.evaluate(el => el === document.activeElement), true);
    assert.equal(await down.getAttribute('aria-disabled'), null);
  }));

test('a press the hub refuses says why and moves nothing', () =>
  at('goals/order', COMPUTER, async (tab, sent, answer) => {
    answer(409, {error: 'the order changed; look again'});
    await tab.getByRole('button', {name: /^Move Customers .* down$/}).click();
    await tab.getByText('Not moved: the order changed; look again').waitFor();
    assert.deepEqual(without(sent[0]!), {do: 'place', goal: 'goal:bread', past: 'goal:ovens'});
    assert.deepEqual((await titles(tab)).slice(0, 2), ['Count the receipts', 'Save late payments']);
  }, /409/));

test('a refusal that arrives after the new order is still said', () =>
  at('goals/order', COMPUTER, async (tab, _sent, answer) => {
    answer(409, {error: 'the order changed; look again'});
    let reply = () => {};
    const held = new Promise<void>(done => (reply = done));
    await tab.route('**/board/goals', async route => (await held, route.fallback()));
    board = swapped();
    await tab.getByRole('button', {name: 'Move Count the receipts down'}).click();
    await tab.clock.runFor(4000);
    await tab.waitForFunction(() => document.querySelector('[role="listitem"] a')?.textContent === 'Save late payments');
    reply();
    await tab.getByText('Not moved: the order changed; look again').waitFor();
  }, /409/));

test('390 px: four segments fit, and the arrows are behind "Change order", for a finger', () => {
  board = ordered(goals(), true);
  return at('goals/order', PHONE, async tab => {
    await tab.getByText('12 goals: 6 move, 4 wait for you, 2 stuck.').waitFor();
    for (const name of ['By project', 'By lead', 'In order', 'Map']) await tab.getByRole('radio', {name}).waitFor();
    await fits(tab);
    assert.equal(await tab.getByRole('button', {name: /^Move /}).count(), 0);
    await tab.getByRole('button', {name: 'Change order'}).click();
    const arrow = tab.getByRole('button', {name: 'Move Count the receipts down'});
    const box = (await arrow.boundingBox())!;
    assert.ok(box.width >= 44 && box.height >= 44, `${box.width} by ${box.height}`);
    await fits(tab);
    await tab.getByRole('button', {name: 'Done'}).click();
    assert.equal(await tab.getByRole('button', {name: /^Move /}).count(), 0);
  });
});

test('under a filter there is no arrow: the row beside is not the order\'s', () =>
  at('goals/order', COMPUTER, async tab => {
    await tab.getByRole('button', {name: 'Move Count the receipts down'}).waitFor({state: 'attached'});
    await tab.getByPlaceholder('Filter').fill('ovens');
    await tab.getByText('Count late payments').waitFor();
    assert.equal(await tab.getByRole('button', {name: /^Move /}).count(), 0);
    // The number stays the one of the whole order.
    await tab.getByText('2.', {exact: true}).waitFor();
  }));

test('a hub that sends no order: no segment, and its address shows the projects', () => {
  board = withGoals();
  return at('goals/order', COMPUTER, async tab => {
    await tab.getByRole('radio', {name: 'By project', checked: true}).waitFor();
    assert.equal(await tab.getByRole('radio', {name: 'In order'}).count(), 0);
  });
});
