// "Needs you" on top of "In order" (#3299): what stands there, answered in its place.
import assert from 'node:assert/strict';
import {beforeEach, test} from 'node:test';
import type {Page} from 'playwright';
import type {Board} from '../src/board.ts';
import type {GoalRow} from '../src/goals.ts';
import {agent, change, CHECKOUT, closing, goalPage, withGoals, WORDS} from './goalsFixture.ts';
import {COMPUTER, PHONE, fits, goalsHub, until, without} from './goalsHub.ts';

const LONG = `${WORDS} ${'It works on every phone and in every country. '.repeat(6)}`.trim();
const goal = {id: CHECKOUT, text: LONG};
const ordered = (): Board => {
  const board = withGoals();
  return {
    ...board,
    inbox: [
      {id: 'q1', blocks: true, goal, ask: {by: agent('checkout-lead'), question: 'What should the order button say?', options: ['Order now', 'Pay'], since: new Date().toISOString()}},
      {id: 'q2', ask: {by: agent('stock-lead'), question: 'Count the stock at night?', options: ['Yes', 'No'], since: new Date().toISOString()}},
    ],
    goals: {...board.goals!, waiting: [{kind: 'change', goal, by: agent('checkout-lead')}], inOrder: {goals: [{id: CHECKOUT, project: 'storefront', text: WORDS, begun: [], free: []}]}},
  };
};
let board = ordered();
let page = goalPage();
const {at} = goalsHub(() => ({board, page, gift: undefined as never}));
beforeEach(() => {
  board = ordered();
  page = {...goalPage(), change: change()};
});
const top = (tab: Page) => tab.getByRole('region', {name: 'Needs you'});
const focusedLine = (tab: Page) => tab.evaluate(() => document.activeElement?.getAttribute('data-need'));

for (const options of [PHONE, COMPUTER]) {
  const {width} = options.viewport;
  test(`${width} px: every need has one button, on top, and the goal's line leads to it`, () =>
    at('goals/order', options, async tab => {
      await top(tab).getByRole('heading', {name: 'Needs you: 3'}).waitFor();
      assert.equal(await top(tab).getByRole('button').count(), 3);
      // New goals are beside the number, not in it.
      assert.equal(await top(tab).getByRole('link', {name: '2 new goals wait for your yes'}).getAttribute('href'), '#goals');
      await top(tab).getByText('Work with no goal').waitFor();
      // A long goal is one line, after the day; its whole words are there for a screen reader.
      const oneLine = async () => {
        const words = top(tab).getByText(`since today · ${LONG}`);
        assert.ok((await words.count()) >= 1);
        for (const box of await words.evaluateAll(all => all.map(el => ({height: el.getBoundingClientRect().height, line: parseFloat(getComputedStyle(el).lineHeight)})))) assert.ok(box.height < box.line * 1.5, `${box.height} of ${box.line}`);
      };
      await oneLine();
      await fits(tab);
      const line = tab.getByRole('link', {name: /^Needs you: .* \(and 1 more\)$/});
      assert.equal(await line.count(), 1);
      // What the hub says of a goal that waits for the person would be the same once more.
      assert.equal(await tab.getByText('Waits for your answer').count(), 0);
      await line.click();
      await tab.getByRole('button', {name: 'Yes, change the goal'}).waitFor();
      await tab.waitForFunction(id => document.activeElement?.getAttribute('data-need') === `change ${id}`, CHECKOUT);
      await oneLine();
      await fits(tab);
    }));

  test(`${width} px: a question is answered in its place, with Undo, and the number goes down at once`, () =>
    at('goals/order', options, async tab => {
      const posts: Record<string, unknown>[] = [];
      await tab.route('**/board/answer', route => {
        posts.push(route.request().postDataJSON() as Record<string, unknown>);
        const pending = {answer: 'Order now', approve: false, held: 'h1', until: new Date(Date.now() + 3_600_000).toISOString()};
        // As the hub does: every board from now on says that it holds the answer.
        board = {...board, inbox: board.inbox!.map(i => (i.id === 'q1' ? {...i, pending} : i))};
        return route.fulfill({json: {held: pending.held, until: pending.until}});
      });
      await top(tab).getByRole('button', {name: 'Answer: What should the order button say?'}).click();
      await fits(tab);
      await top(tab).getByRole('button', {name: /Order now/}).click();
      await top(tab).getByRole('button', {name: 'Undo'}).waitFor();
      await top(tab).getByRole('heading', {name: 'Needs you: 2'}).waitFor();
      assert.equal(await focusedLine(tab), 'q1');
      assert.equal(posts[0]!.ask, 'q1');
      assert.equal(posts[0]!.answer, 'Order now');
      // The next question is opened: the first one can still be taken back.
      await top(tab).getByRole('button', {name: 'Answer: Count the stock at night?'}).click();
      await top(tab).getByRole('button', {name: /^Yes/}).waitFor();
      await top(tab).getByRole('button', {name: 'Undo'}).waitFor();
      // It stays over the next boards.
      await tab.clock.runFor(7000);
      await top(tab).getByRole('button', {name: 'Undo'}).waitFor();
      // The goal's line names what is left.
      await tab.getByRole('link', {name: /^Needs you: (?!.*more\))/}).waitFor();
      await fits(tab);
    }));
}

test('a goal\'s own question is answered there, and the next board takes its line away', () =>
  at('goals/order', COMPUTER, async (tab, sent) => {
    await top(tab).getByRole('button', {name: /^Read and answer/}).click();
    await tab.getByRole('button', {name: 'Yes, change the goal'}).click();
    await until(tab, () => sent.length === 1);
    assert.deepEqual(without(sent[0]!), {do: 'change-yes', goal: CHECKOUT, proposal: 'pp1'});
    board = {...board, goals: {...board.goals!, waiting: []}};
    await tab.clock.runFor(4000);
    await top(tab).getByRole('heading', {name: 'Needs you: 2'}).waitFor();
  }));

test('a goal that asks to be closed opens with its two answers', () => {
  page = {...goalPage(), closing: closing()};
  board = {...board, goals: {...board.goals!, waiting: [{kind: 'close', goal, by: agent('checkout-lead')}]}};
  return at('goals/order', PHONE, async (tab, sent) => {
    await top(tab).getByText('Close this goal as reached?').waitFor();
    await top(tab).getByRole('button', {name: /^Read and answer/}).click();
    await tab.getByText('An order goes through in 48 seconds.').waitFor();
    await tab.getByRole('button', {name: 'Not yet…'}).waitFor();
    await fits(tab);
    await tab.getByRole('button', {name: 'Yes, close the goal'}).click();
    await until(tab, () => sent.length === 1);
    assert.deepEqual(without(sent[0]!), {do: 'close', goal: CHECKOUT, outcome: 'reached', proposal: 'pc1'});
  });
});

test('a wait on the person leads to where it is ended: its pull request, or its goal', () => {
  const since = new Date().toISOString();
  const url = 'https://example.com/acme/storefront/pull/221';
  board = {...board, inbox: [], goals: {...board.goals!, waiting: [
    {kind: 'wait', goal, what: 'Check addresses in Ireland', pr: {number: 221, url}, since},
    {kind: 'wait', goal, what: 'Order the card reader', since},
    {kind: 'wait', goal, what: 'The summary on the board waits for your yes', since},
  ]}};
  return at('goals/order', PHONE, async tab => {
    await top(tab).getByRole('heading', {name: 'Needs you: 3'}).waitFor();
    await top(tab).getByText('Look at PR #221: Check addresses in Ireland').waitFor();
    assert.equal(await top(tab).getByRole('link', {name: 'Open PR #221'}).getAttribute('href'), url);
    for (const name of ['Open the goal', 'Read and answer']) assert.equal(await top(tab).getByRole('link', {name}).getAttribute('href'), `#goals/${CHECKOUT}`);
    await fits(tab);
    await top(tab).getByRole('link', {name: 'Open the goal'}).click();
    await tab.getByRole('heading', {name: WORDS}).waitFor();
  });
});

test('an answer the hub refuses while the next question is open: its line says so, and its card why', () =>
  at('goals/order', COMPUTER, async tab => {
    let refuse = () => {};
    const held = new Promise<void>(done => (refuse = done));
    await tab.route('**/board/answer', async route => (await held, route.fulfill({status: 500, json: {error: 'the log is locked'}})));
    await top(tab).getByRole('button', {name: 'Answer: What should the order button say?'}).click();
    await top(tab).getByRole('button', {name: /Order now/}).click();
    await top(tab).getByRole('heading', {name: 'Needs you: 2'}).waitFor();
    await top(tab).getByRole('button', {name: 'Answer: Count the stock at night?'}).click();
    refuse();
    const line = top(tab).locator('[data-need="q1"]');
    await line.getByText(/^not sent · since today · /).waitFor();
    await top(tab).getByRole('heading', {name: 'Needs you: 3'}).waitFor();
    // The question being read stays open.
    await top(tab).getByRole('button', {name: 'Close: Count the stock at night?'}).waitFor();
    await line.getByRole('button', {name: /^Answer/}).click();
    await line.getByText('Not saved: the log is locked').waitFor();
    await line.getByRole('button', {name: 'Try again'}).waitFor();
  }, /500/));

test('a goal\'s press refused while the next line is open: the reason is in view, and Close folds it', () =>
  at('goals/order', COMPUTER, async tab => {
    let refuse = () => {};
    let posts = 0;
    const held = new Promise<void>(done => (refuse = done));
    await tab.route('**/board/goals', async route => (posts++, await held, route.fulfill({status: 500, json: {error: 'the log is locked'}})));
    await top(tab).getByRole('button', {name: /^Read and answer/}).click();
    await tab.getByRole('button', {name: 'Yes, change the goal'}).click();
    await top(tab).getByRole('button', {name: 'Answer: Count the stock at night?'}).click();
    const line = top(tab).locator(`[data-need="change ${CHECKOUT}"]`);
    await line.getByRole('heading', {name: 'Change this goal?'}).waitFor();
    refuse();
    await line.getByText('Not saved: the log is locked').waitFor();
    await line.getByText(/^not sent · /).waitFor();
    await top(tab).getByRole('button', {name: 'Close: Count the stock at night?'}).waitFor();
    await line.getByRole('button', {name: /^Close: /}).click();
    await line.getByText('Not saved: the log is locked').waitFor({state: 'detached'});
    await line.getByText(/^not sent · /).waitFor();
    // Only the folded one went, and it opens again with its two answers.
    await top(tab).getByRole('button', {name: 'Close: Count the stock at night?'}).waitFor();
    await line.getByRole('button', {name: /^Read and answer/}).click();
    await line.getByRole('button', {name: 'Yes, change the goal'}).waitFor();
    assert.equal(posts, 1);
  }, /500/));

test('words typed in a card are there again after Close', () =>
  at('goals/order', COMPUTER, async tab => {
    await top(tab).getByRole('button', {name: 'Answer: Count the stock at night?'}).click();
    await top(tab).getByRole('textbox').fill('Only on Mondays');
    await top(tab).getByRole('button', {name: 'Close: Count the stock at night?'}).click();
    assert.equal(await top(tab).getByRole('textbox').count(), 0);
    await top(tab).getByRole('button', {name: 'Answer: Count the stock at night?'}).click();
    assert.equal(await top(tab).getByRole('textbox').inputValue(), 'Only on Mondays');
  }));

test('a filter hides goals, never what needs the person', () =>
  at('goals/order', COMPUTER, async tab => {
    await tab.getByPlaceholder('Filter').fill('no such goal');
    await tab.getByRole('heading', {name: 'Nothing matches the filter'}).waitFor();
    await top(tab).getByRole('heading', {name: 'Needs you: 3'}).waitFor();
  }));

test('nothing needs the person: it says so', () => {
  board = {...board, inbox: [], goals: {...board.goals!, waiting: [], counts: {...board.goals!.counts, proposed: 0}}};
  return at('goals/order', PHONE, async tab => {
    await top(tab).getByRole('heading', {name: 'Nothing needs you'}).waitFor();
    assert.equal(await top(tab).getByRole('button').count(), 0);
    assert.equal(await top(tab).getByText('for your yes').count(), 0);
    await fits(tab);
  });
});

test('only a new goal waits: the page does not say that nothing needs the person', () => {
  board = {...board, inbox: [], goals: {...board.goals!, waiting: [], counts: {...board.goals!.counts, proposed: 1}}};
  return at('goals/order', PHONE, async tab => {
    const line = top(tab).getByRole('link', {name: '1 new goal waits for your yes'});
    await line.waitFor();
    assert.equal(await top(tab).getByRole('heading').count(), 0);
    assert.equal(await tab.getByText(/Nothing (else )?needs you/).count(), 0);
    await fits(tab);
    await line.click();
    await tab.getByRole('radio', {name: 'By project', checked: true}).waitFor();
  });
});

const STEP = 'Turn on card payments in the bank’s own app';
/** Two goals in order; those of `steps` have a step of the person that no card stands for. */
const stepped = (steps: number): Board => {
  const more = {id: 'goal:stock', project: 'storefront', text: 'The stock is right every morning.', name: 'The stock is right', begun: [], free: []};
  const first = {...ordered().goals!.inOrder!.goals[0]!, name: 'Pay on one page'};
  const all = [more, first].map((g, at) => (at >= 2 - steps ? {...g, steps: [STEP]} : g));
  return {...board, inbox: [], goals: {...board.goals!, waiting: [], counts: {...board.goals!.counts, proposed: 0}, inOrder: {goals: all}}};
};

for (const options of [PHONE, COMPUTER])
  test(`${options.viewport.width} px: a goal below with a step and no card: a quiet line in place of "Nothing needs you" leads to it`, () => {
    board = stepped(1);
    return at('goals/order', options, async tab => {
      const line = top(tab).getByRole('link', {name: '1 goal below waits for you', exact: true});
      await line.waitFor();
      assert.equal(await top(tab).getByRole('heading').count(), 0, 'no number and no "Nothing needs you"');
      assert.equal(await top(tab).getByRole('button').count(), 0);
      await tab.getByText(`Needs you: ${STEP}`).waitFor();
      await fits(tab);
      // Also where the filter hides the goal.
      await tab.getByPlaceholder('Filter').fill('The stock');
      await tab.getByText(`Needs you: ${STEP}`).waitFor({state: 'detached'});
      await line.click();
      await tab.waitForFunction(id => document.activeElement?.closest('[data-goal]')?.getAttribute('data-goal') === id, CHECKOUT);
      assert.equal(await tab.getByPlaceholder('Filter').inputValue(), '');
    });
  });

test('several goals below are counted in the quiet line, and a card on top or a new goal takes its place', () => {
  board = stepped(2);
  return at('goals/order', COMPUTER, async tab => {
    await top(tab).getByRole('link', {name: '2 goals below wait for you', exact: true}).waitFor();
    board = {...stepped(2), inbox: [ordered().inbox![1]!]};
    await tab.clock.runFor(4000);
    await top(tab).getByRole('heading', {name: 'Needs you: 1'}).waitFor();
    assert.equal(await top(tab).getByText('below').count(), 0);
    const now = stepped(2);
    board = {...now, goals: {...now.goals!, counts: {...now.goals!.counts, proposed: 1}}};
    await tab.clock.runFor(4000);
    await top(tab).getByRole('link', {name: '1 new goal waits for your yes'}).waitFor();
    assert.equal(await top(tab).getByText('below').count(), 0);
  });
});

test('a step with no card: both lists say that the goal waits for the person', () => {
  const now = stepped(1);
  const row: GoalRow = {...now.goals!.rows.find(r => r.id === CHECKOUT)!, holds: {line: 'operator', text: 'Waits for you', since: new Date().toISOString(), rest: STEP}};
  board = {...now, goals: {...now.goals!, rows: now.goals!.rows.map(r => (r.id === CHECKOUT ? row : r))}};
  return at('goals', COMPUTER, async tab => {
    for (const name of ['By project', 'By lead']) {
      await tab.getByText(name, {exact: true}).click();
      await tab.getByRole('radio', {name, checked: true}).waitFor();
      await tab.getByText(new RegExp(`^Waits for you, .*: ${STEP}`)).waitFor();
    }
  });
});
