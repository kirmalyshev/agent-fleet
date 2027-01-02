// The ways from a name to its item (#2918).
import assert from 'node:assert/strict';
import {test} from 'node:test';
import {rest} from './fleetFixture.ts';
import {goalPage, goalsBoard, CHECKOUT, WORDS} from './goalsFixture.ts';
import {fakeHub} from './harness.ts';

const BUSY = 'agent:studio/storefront/checkout-implementer-with-a-very-long-name';
const REVIEWER = 'agent:studio/storefront/payments-reviewer';
const data = () => {
  const board = rest();
  const task = board.state.tasks['task:acme/storefront#418'] as {goal?: {goal: string}};
  task.goal = {goal: CHECKOUT};
  (board.state.tasks['task:acme/storefront#421'] as {goal?: {goal: string}}).goal = {goal: 'goal:ended-long-ago'};
  board.goals = goalsBoard();
  board.goals.rows.find(r => r.id === CHECKOUT)!.lead = {agent: 'agent:mini/unplaced/export-helper'};
  board.findings = [
    {kind: 'heavy', subject: BUSY, detail: 'over the memory limit'},
    {kind: 'duplicate', subject: `${REVIEWER} + agent:mini/unplaced/gone-helper`, detail: 'two agents in one worktree'},
    {kind: 'forgotten', subject: 'w3', detail: 'nobody holds it'},
  ];
  return board;
};
const {open} = fakeHub(path => {
  if (path === '/board') return data();
  if (path === '/board/panes') return {panes: [{agent: REVIEWER, role: 'domain-lead', domain: 'storefront', host: 'studio', life: '1', state: 'idle'}]};
  return undefined;
});
const wide = {viewport: {width: 1440, height: 900}};

test('a name opens its pane, without one its row in Agents, and one that is not up stays text', () =>
  open('#tasks&token=good', wide, async tab => {
    await tab.goto(tab.url().replace(/#.*/, '#findings'));
    await tab.getByRole('button', {name: /duplicate/}).waitFor();
    // Until the panes are answered the name leads to its row in Agents.
    await tab.locator(`a[href="#panes/${encodeURIComponent(REVIEWER)}"]`, {hasText: 'payments-reviewer'}).waitFor();
    await tab.getByText('gone-helper (not up any more)').waitFor();
    assert.equal(await tab.getByRole('link', {name: /gone-helper/}).count(), 0);
    await tab.getByRole('link', {name: 'checkout-implementer-with-a-very-long-name'}).click();
    await tab.getByRole('heading', {level: 1, name: 'Agents'}).waitFor();
    await tab.locator('[data-marked]').getByText('checkout-implementer-with-a-very-long-name').waitFor();
  }));

test('the address of an agent that is not up says so', () =>
  open('#agents%2Fx&token=good', wide, async tab => {
    await tab.goto(tab.url().replace(/#.*/, '#agents/agent%3Amini%2Funplaced%2Fgone-helper'));
    await tab.getByText('gone-helper is not up any more.').waitFor();
    await tab.getByText('payments-reviewer').first().waitFor();
  }));

test('a task leads to its goal, its blockers open, and its address shows it alone', () =>
  open('#token=good', wide, async tab => {
    await tab.goto(tab.url().replace(/#.*/, '#tasks'));
    await tab.getByRole('link', {name: WORDS}).waitFor();
    assert.equal(await tab.getByRole('link', {name: WORDS}).getAttribute('href'), `#goals/${CHECKOUT}`);
    await tab.getByRole('link', {name: 'an ended goal'}).waitFor();
    assert.equal(await tab.getByText('the sandbox key of the payment provider').isVisible(), false);
    await tab.getByRole('button', {name: '1'}).click();
    await tab.getByText('the sandbox key of the payment provider').waitFor();
    await tab.goto(tab.url().replace(/#.*/, '#tasks/task=task%3Aacme%2Fstorefront%23421'));
    await tab.getByRole('heading', {name: 'Show the delivery price before the last step'}).waitFor();
    assert.equal(await tab.getByText('Keep the basket when').count(), 0);
    await tab.goto(tab.url().replace(/#.*/, '#tasks/task=task%3Aacme%2Fstorefront%231'));
    await tab.getByText('This task is not on the board any more.').waitFor();
  }));

test('the address of a worktree and of a resource marks it, and says when it is gone', () =>
  open('#token=good', wide, async tab => {
    // A quiet one is folded: the address opens it.
    await tab.goto(tab.url().replace(/#.*/, '#findings'));
    await tab.getByRole('link', {name: 'w3'}).click();
    await tab.locator('[data-marked]').getByText('chore/remove-the-old-seasonal-banner-for-good').waitFor();
    await tab.goto(tab.url().replace(/#.*/, '#worktrees/nothing'));
    await tab.getByText('That worktree is not there any more.').waitFor();
    await tab.goto(tab.url().replace(/#.*/, '#resources/lock%3Amini%2Fbrowser'));
    await tab.locator('[data-marked]').getByText('lock:mini/browser').waitFor();
    await tab.goto(tab.url().replace(/#.*/, '#resources/lock%3Anone'));
    await tab.getByText('That resource is not held any more.').waitFor();
  }));

test('a lead with no task has its goal on its Kanban card, a link', () =>
  open('#token=good', wide, async tab => {
    await tab.goto(tab.url().replace(/#.*/, '#kanban'));
    const goal = tab.getByText('Leads:').getByRole('link', {name: WORDS});
    assert.equal(await goal.getAttribute('href'), `#goals/${CHECKOUT}`);
    assert.equal(await tab.getByText('no task', {exact: true}).count(), 0);
  }));

const {open: ended} = fakeHub((path, query) => {
  if (path === '/board') return data();
  if (path === '/board/goals/goal' && query?.get('id') === 'goal:ended-long-ago') return {...goalPage(), id: 'goal:ended-long-ago', phase: 'reached'};
  return undefined;
});

// A press never opens an empty page: an ended goal has its page, one the hub does not have says so.
test('the link of an ended goal opens its page, and a goal the hub does not have says so', () =>
  ended('#token=good', wide, async tab => {
    await tab.goto(tab.url().replace(/#.*/, '#tasks'));
    await tab.getByRole('link', {name: 'an ended goal'}).click();
    await tab.getByRole('heading', {level: 1}).filter({hasText: WORDS}).waitFor();
    await tab.getByText('Reached', {exact: true}).first().waitFor();
    await tab.goto(tab.url().replace(/#.*/, '#goals/goal:gone'));
    await tab.getByRole('heading', {name: 'There is no such goal'}).waitFor();
  }, /404/));
