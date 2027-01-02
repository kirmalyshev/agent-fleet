// "In order" on the Goals tab (#2576): what it draws at a computer's and a phone's width, what an
// arrow sends, and where the focus is after the row moved.
import assert from 'node:assert/strict';
import {beforeEach, test} from 'node:test';
import type {Page} from 'playwright';
import type {Board} from '../src/board.ts';
import type {OrderedGoal, SameWaits} from '../src/goals.ts';
import {agent, withGoals} from './goalsFixture.ts';
import {COMPUTER, PHONE, fits, goalsHub, until, without} from './goalsHub.ts';

const id = (n: number) => `task:shop/bakery#${n}`;
const outside = (): SameWaits[] => [
  {kind: 'outside', who: 'the flour supplier', tasks: [{id: id(30), title: 'Say what is in each bread', goal: 'goal:bread', since: new Date().toISOString()}]},
  {kind: 'time', tasks: [{id: id(31), title: 'Judge a week of orders', since: new Date().toISOString(), until: new Date(Date.now() + 9 * 86_400_000).toISOString(), looks: 'shop-lead'}]},
];
const task = (n: number, title: string, kind: 'todo' | 'working' | 'blocked' = 'todo') => ({id: `task:shop/bakery#${n}`, kind, title, since: new Date().toISOString()});
const goals = (): OrderedGoal[] => [
  {
    id: 'goal:bread', project: 'bakery', text: 'Customers order bread online and pick it up the same day.', name: 'Bread is sold online', lead: {agent: agent('shop-lead')}, person: true, down: true,
    begun: [],
    work: [{id: id(20), title: 'Take card payments', does: 'works', agent: agent('payments')}, {id: id(22), title: 'Bake at night', does: 'rests', agent: agent('ovens')}, {id: id(23), title: 'Sell old bread', does: 'rests', agent: agent('ovens')}],
    own: [{kind: 'not-said', tasks: [{id: id(21), title: 'Print the labels', ends: 'Monday'}]}],
    free: [{...task(1, 'Count the receipts'), person: true}, task(2, 'Save late payments'), task(3, 'Check sold-out breads'), task(4, 'Send the oven slots'), task(5, 'List the pickup code'), task(6, 'Show the opening hours')],
    next: agent('shop-lead'),
  },
  {id: 'goal:ovens', project: 'bakery', text: 'The ovens are planned from the orders, not by hand.', name: 'The ovens are planned', lead: {agent: agent('ovens-lead')}, up: true, begun: [], free: [task(7, 'Count late payments')], next: agent('ovens-lead')},
];
const ordered = (list = goals(), writes = false): Board => {
  const board = withGoals();
  return {...board, goals: {...board.goals!, inOrder: {goals: list, outside: outside()}, ...(writes && {writes: true as const})}};
};
let board = ordered();
const {at} = goalsHub(() => ({board, page: undefined as never, gift: undefined as never}));
beforeEach(() => {
  board = ordered();
});

const titles = (tab: Page) => tab.getByRole('list', {name: /^Not started, Bread/}).getByRole('listitem').evaluateAll(rows => rows.map(row => row.querySelector('a')!.textContent));
const swapped = () => {
  const list = goals();
  const free = list[0]!.free;
  [free[0], free[1]] = [free[1]!, free[0]!];
  return ordered(list);
};
const unfold = (tab: Page, name = /Bread is sold online/) => tab.getByRole('button', {name}).and(tab.locator('[aria-expanded]')).click();
const focused = (tab: Page) => tab.evaluate(() => document.activeElement?.getAttribute('aria-label') ?? document.activeElement?.textContent ?? '');

for (const options of [COMPUTER, PHONE]) {
  const {width} = options.viewport;
  test(`${width} px: a goal is its name and lines, and opens to its groups`, () =>
    at('goals/order', options, async tab => {
      await tab.getByText('12 goals.', {exact: true}).waitFor();
      await tab.getByText('the flour supplier, since today.').waitFor();
      for (const words of ['Count the receipts', 'Take card payments', 'Led by']) assert.equal(await tab.getByText(words).count(), 0, words);
      await fits(tab);
      await unfold(tab);
      for (const [name, n] of [['Waits outside the fleet', 1], ['In work', 3], ['Waits for our own work', 1], ['Not started, in this order', 6]] as const) {
        const group = tab.getByRole('region', {name, exact: true});
        await group.getByRole('heading', {name, exact: true}).waitFor();
        await group.getByText(String(n), {exact: true}).first().waitFor();
      }
      for (const words of ['payments is at work', 'not said for whom, until Monday', 'next for shop-lead', 'Show the opening hours']) await tab.getByText(words).waitFor();
      assert.equal(await tab.getByText('Bake at night').count(), 0);
      await tab.getByRole('button', {name: '2 have an agent that rests at this moment'}).click();
      await tab.getByText('Bake at night').waitFor();
      assert.equal(await tab.getByRole('link', {name: 'About this goal'}).getAttribute('href'), '#goals/goal:bread');
      await fits(tab);
      // The other goal has only what nobody has begun.
      await unfold(tab);
      await unfold(tab, /The ovens are planned/);
      await tab.getByText('next for ovens-lead').waitFor();
      assert.equal(await tab.getByRole('region', {name: 'In work', exact: true}).count(), 0);
    }));
}

test('no arrow leads out of the list, and the keyboard opens a goal', () =>
  at('goals/order', COMPUTER, async tab => {
    await tab.getByRole('button', {name: /Bread is sold online/}).and(tab.locator('[aria-expanded]')).focus();
    await tab.keyboard.press('Enter');
    await tab.getByRole('button', {name: 'Move Count the receipts down'}).waitFor();
    assert.equal(await tab.getByRole('button', {name: 'Move Count the receipts up'}).count(), 0);
    assert.equal(await tab.getByRole('button', {name: 'Move Show the opening hours down'}).count(), 0);
    assert.equal(await tab.getByRole('img', {name: 'placed by you'}).count(), 2);
  }));

test('what waits outside is said over all goals, and a press fills the field about the task', () =>
  at('goals/order', COMPUTER, async tab => {
    const asked: string[] = [];
    await tab.route('**/board/say**', route => {
      asked.push(route.request().url());
      return route.fulfill({json: {to: {agent: agent('shop-lead'), as: 'owner'}, questions: [], said: []}});
    });
    await tab.getByRole('button', {name: 'Waits outside the fleet: 2 things hold 2 tasks'}).click();
    await tab.getByText('Nothing for you to do.').waitFor();
    assert.equal(await tab.getByText('Nothing for you to do.').count(), 1, 'only what ends by itself');
    await tab.getByRole('button', {name: 'Waits outside the fleet: 2 things hold 2 tasks'}).click();
    await unfold(tab);
    await tab.getByRole('link', {name: 'No day is set to look again.'}).click();
    const field = tab.getByRole('textbox', {name: 'Your words'});
    assert.equal(await field.inputValue(), 'No day is set to look again. Please set one.');
    await tab.getByText('Goes to shop-lead, who has this task.').waitFor();
    assert.ok(asked.some(url => decodeURIComponent(url).includes(id(30))), asked.join());
    await field.fill('They sent the list.');
    // The person's own words are not written over.
    await tab.getByRole('link', {name: 'No day is set to look again.'}).click();
    assert.equal(await field.inputValue(), 'They sent the list.');
  }));

test('a step of the person with no card is said in the goal\'s row, and the top does not count it', () => {
  const list = goals();
  list[0] = {...list[0]!, steps: ['Turn on card payments'], beside: {line: 'moves', text: '1 agent at work'}};
  board = ordered(list);
  const row = {...board.goals!.rows[0]!, id: 'goal:bread', way: {done: 1, working: 1, yours: 0, held: 2, todo: 0}, holds: {line: 'stuck' as const, text: 'Held: Turn on card payments'}};
  board.goals!.rows = [row, ...board.goals!.rows.slice(1)];
  return at('goals/order', COMPUTER, async tab => {
    await tab.getByText('Needs you: Turn on card payments').waitFor();
    assert.equal(await tab.getByRole('link', {name: /Turn on card payments/}).count(), 0);
    await tab.getByText('1 agent is at work.').waitFor();
    assert.equal(await tab.getByText('Held: Turn on').count(), 0, 'not said twice');
    await tab.getByRole('img', {name: 'Tasks: 1 done, 1 with an agent, 1 for you, 1 held'}).waitFor();
  });
});

test('a task waits for your answer only while its card stands on top', () => {
  const list = goals();
  list[0] = {...list[0]!, work: [{id: id(20), title: 'Take card payments', does: 'asks', agent: agent('payments')}]};
  const card = {id: 'q1', goal: {id: 'goal:bread', text: 'Bread'}, ask: {by: agent('payments'), question: 'Which bank?', options: ['Ours', 'Theirs'], task: id(20), since: new Date().toISOString()}};
  board = {...ordered(list), inbox: [card]};
  return at('goals/order', COMPUTER, async tab => {
    await unfold(tab);
    await tab.getByText('waits for your answer').waitFor();
    board = {...ordered(list), inbox: []};
    await tab.clock.runFor(4000);
    await tab.getByText('Take card payments').waitFor();
    await tab.waitForFunction(() => !document.body.textContent?.includes('waits for your answer'));
  });
});

test('an older hub sends no groups: its one list stands in their place', () => {
  const list = goals().map(({name, work, own, ...goal}) => ({...goal, begun: [{...task(21, 'Print the labels', 'blocked'), why: 'waits for the printer'}]}));
  board = ordered(list);
  delete board.goals!.inOrder!.outside;
  return at('goals/order', COMPUTER, async tab => {
    await unfold(tab, /Customers order bread online/);
    await tab.getByRole('region', {name: 'Under way or blocked'}).getByText('waits for the printer').waitFor();
    await tab.getByText('Show the opening hours').waitFor();
    assert.equal(await tab.getByText('Waits outside the fleet').count(), 0);
  });
});

test('an arrow names the row it goes past, and the focus stays with the row that moved', () =>
  at('goals/order', COMPUTER, async (tab, sent) => {
    await unfold(tab);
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
    await unfold(tab);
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
    await unfold(tab);
    await tab.getByRole('button', {name: 'Move Bread is sold online down'}).click();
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
    await unfold(tab);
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
    await tab.getByText('12 goals.', {exact: true}).waitFor();
    for (const name of ['By project', 'By lead', 'In order', 'Map']) await tab.getByRole('radio', {name}).waitFor();
    await fits(tab);
    assert.equal(await tab.getByRole('button', {name: /^Move /}).count(), 0);
    await unfold(tab);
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
    await unfold(tab);
    await tab.getByRole('button', {name: 'Move Count the receipts down'}).waitFor();
    // A goal opens where only its task matches.
    await tab.getByPlaceholder('Filter').fill('late payments');
    await tab.getByText('Count late payments').waitFor();
    assert.equal(await tab.getByRole('button', {name: /^Move /}).count(), 0);
    // The number stays the one of the whole order.
    await tab.getByPlaceholder('Filter').fill('ovens are');
    await tab.getByRole('button', {name: '2 The ovens are planned'}).waitFor();
  }));

test('a hub that sends no order: no segment, and its address shows the projects', () => {
  board = withGoals();
  return at('goals/order', COMPUTER, async tab => {
    await tab.getByRole('radio', {name: 'By project', checked: true}).waitFor();
    assert.equal(await tab.getByRole('radio', {name: 'In order'}).count(), 0);
  });
});
