// What a person does on the Goals tab (#2166): the press the hub
// gets, and what a failed, repeated or double one does.
import assert from 'node:assert/strict';
import {beforeEach, test} from 'node:test';
import type {Page, Route} from 'playwright';
import type {Board} from '../src/board.ts';
import {agent, change, CHECKOUT, closing, GIFT, GIFT_ID, byLeads, decisions, goalPage, history, noGoal, proposedPage, reached, WORDS, withGoals} from './goalsFixture.ts';
import {fakeHub, overflow} from './harness.ts';

let board: Board = withGoals();
let page = goalPage();
let gift = proposedPage();
const {open} = fakeHub((path, query) => {
  if (path === '/board') return board;
  if (path === '/board/goals/history') return history();
  if (path === '/board/goals/reached') return reached();
  if (path === '/board/goals/none') return noGoal();
  if (path === '/board/goals/decisions') return query?.get('who') === 'leads' ? byLeads() : decisions();
  if (path === '/board/goals/goal') return query?.get('id') === GIFT_ID ? gift : page;
});
beforeEach(() => {
  board = withGoals();
  page = goalPage();
  gift = proposedPage();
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
      assert.equal(await tab.getByRole('button', {name: 'Save'}).isDisabled(), true);
      await tab.getByLabel('How we will know it').fill('In under a minute.');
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
      assert.deepEqual(without(sent[1]), {do: 'reword', goal: CHECKOUT, on: 3, text: WORDS, known: 'In under a minute.', why: 'Faster'});
    }, /500/));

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

test('a fleet with no goal yet says what to do', () => {
  board = {...board, goals: {...withGoals().goals!, rows: [], byLead: [], projects: []}};
  return open('#tab=goals&token=good', COMPUTER, async tab => {
    await tab.getByRole('heading', {name: 'No goals yet'}).waitFor();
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

test('a question is answered on the goal’s page with the Inbox’s card, Undo included; an ended goal has no Change', () => {
  page = {...page, phase: 'reached'};
  board = {...board, inbox: [{...board.inbox![0], ask: {...board.inbox![0].ask, question: 'What should the order button say?', options: ['Pay now', 'Order now']}}]};
  return at(goal, COMPUTER, async tab => {
    const card = tab.locator('[data-card="q1"]');
    const answered: Record<string, unknown>[] = [];
    await tab.route('**/board/answer', route => (answered.push(route.request().postDataJSON() as Record<string, unknown>), route.fulfill({json: {held: 'h1', until: new Date(Date.now() + 8000).toISOString()}})));
    await card.getByText('Pay now').click();
    await card.getByRole('button', {name: /Undo/}).waitFor();
    await until(tab, () => answered.length === 1);
    assert.equal(answered[0].answer, 'Pay now');
    // The hub shows the held answer on the question, and drops it from the goal: the card stays.
    board = {...board, inbox: [{...board.inbox![0], pending: {answer: 'Pay now', approve: false, held: 'h1', until: new Date(Date.now() + 8000).toISOString()}}]};
    page = {...page, asks: [], waits: 0};
    await tab.waitForTimeout(3500);
    await card.getByRole('button', {name: /Undo/}).waitFor();
    await fits(tab);
    assert.equal(await tab.getByRole('button', {name: 'Change', exact: true}).count(), 0);
  });
});

test('on a phone a question opens its screen, and Back returns to the goal', () =>
  at(goal, PHONE, async tab => {
    await tab.getByRole('link', {name: /What should the order button say/}).click();
    await tab.getByRole('button', {name: 'Back', exact: true}).click();
    await tab.getByRole('button', {name: 'Change', exact: true}).waitFor();
    assert.match(tab.url(), /#goals\/goal/);
  }));

const proposed = `goals/${GIFT_ID}`;
/** The board as a hub sends it while it holds "Not a goal". */
const holding = (on: boolean) => {
  const next = withGoals();
  if (on) next.goals!.rows.find(r => r.id === GIFT_ID)!.notAGoal = {held: 'h1', until: new Date(Date.now() + 8000).toISOString()};
  return next;
};

for (const options of [PHONE, COMPUTER]) {
  const {width} = options.viewport;
  test(`a proposed goal at ${width} px: accepted, or not a goal with an Undo and no question`, () =>
    at(proposed, options, async (tab, sent, answer) => {
      await tab.getByText('by the coordinator,', {exact: false}).waitFor();
      assert.equal(await tab.getByRole('button', {name: 'Change', exact: true}).count(), 0);
      await fits(tab);
      answer(200, {now: new Date().toISOString(), held: 'h1', until: new Date(Date.now() + 8000).toISOString()});
      board = holding(true);
      await tab.getByRole('button', {name: 'Not a goal'}).click();
      await tab.getByRole('button', {name: 'Undo'}).waitFor();
      assert.equal(await tab.getByRole('dialog').count(), 0);
      assert.deepEqual(without(sent[0]), {do: 'close', goal: GIFT_ID, outcome: 'dropped', hold: true});
      // The list folds the same row, with the same Undo, and asks nothing about it.
      await tab.evaluate(() => void (location.hash = 'goals'));
      await tab.getByText('Not a goal. Its tasks stay', {exact: false}).waitFor();
      await tab.getByText(GIFT).waitFor();
      await fits(tab);
      answer(200, {now: new Date().toISOString()});
      board = holding(false);
      await tab.getByRole('button', {name: 'Undo'}).click();
      await tab.getByRole('button', {name: 'Undo'}).waitFor({state: 'detached'});
      assert.deepEqual(without(sent[1]), {do: 'take-back', goal: GIFT_ID, held: 'h1'});
      await tab.evaluate(to => void (location.hash = to), proposed);
      await tab.getByRole('button', {name: 'Accept', exact: true}).click();
      await until(tab, () => sent.length === 3);
      assert.deepEqual(without(sent[2]), {do: 'accept', goal: GIFT_ID, version: 1});
    }));
}

test('“Not a goal” that fails says so, and the next try is the same press', () =>
  at(proposed, PHONE, async (tab, sent, answer) => {
    answer(500, {error: 'the log is locked'});
    await tab.getByRole('button', {name: 'Not a goal'}).click();
    await tab.getByText('Not saved: the log is locked').waitFor();
    await tab.getByRole('button', {name: 'Try again'}).click();
    await until(tab, () => sent.length === 2);
    assert.equal(sent[0].press, sent[1].press);
  }, /500/));

test('a phone’s menu rows are a finger high, and a failed window keeps Save in the screen', () =>
  at(goal, {...PHONE, viewport: {width: 390, height: 560}}, async (tab, _sent, answer) => {
    await tab.getByRole('button', {name: 'Change', exact: true}).click();
    await tab.getByRole('menuitem', {name: 'Reword'}).waitFor();
    // The menu grows out of its button: measured once it has its size.
    await tab.waitForTimeout(600);
    for (const row of await tab.getByRole('menuitem').all()) assert.ok((await row.boundingBox())!.height >= 44, String((await row.boundingBox())!.height));
    await tab.getByRole('menuitem', {name: 'Reword'}).click();
    await tab.getByLabel('How we will know it').fill('In under a minute.');
    answer(500, {error: 'the log is locked'});
    const save = tab.getByRole('button', {name: 'Save'});
    await save.click();
    await tab.getByText('Not saved: the log is locked').waitFor();
    const [button, box] = [(await save.boundingBox())!, (await tab.getByRole('dialog').boundingBox())!];
    assert.ok(box.y >= 0 && box.y + box.height <= 560, 'the window is in the screen');
    assert.ok(box.y + box.height - (button.y + button.height) >= 8, `there is room under Save ${JSON.stringify([box, button])}`);
    await tab.screenshot({path: process.env.SHOT ?? '/dev/null', type: 'png'});
  }, /500/));

test('rewording a proposed goal accepts it with the same press', () =>
  at(`goals/${GIFT_ID}`, PHONE, async (tab, sent) => {
    await tab.getByRole('button', {name: 'Reword'}).click();
    await tab.getByText('This makes version 2 and accepts the goal.', {exact: false}).waitFor();
    await tab.getByRole('button', {name: 'Save and accept'}).click();
    await tab.getByRole('dialog').waitFor({state: 'detached'});
    assert.equal(sent.length, 1);
    assert.equal(sent[0].accept, true);
    assert.equal(sent[0].do, 'reword');
  }));

test('words that come while the window is open are shown, and the press stands on the ones it opened with', () =>
  at(goal, COMPUTER, async (tab, sent, answer) => {
    await tab.getByRole('button', {name: 'Change', exact: true}).click();
    await tab.getByRole('menuitem', {name: 'Reword'}).click();
    await tab.getByLabel('What should be true in the end').fill('My own words.');
    const theirs = {version: 4, text: 'The lead’s words.', known: page.words.known};
    page = {...page, words: {...page.words, ...theirs, by: 'agent:studio/acme/checkout-lead'}};
    await tab.clock.runFor(4000);
    await tab.getByText('New words came while you wrote: version 4').waitFor();
    await tab.getByText('“The lead’s words.”', {exact: false}).waitFor();
    assert.equal(await tab.getByLabel('What should be true in the end').inputValue(), 'My own words.');
    answer(409, {error: 'the words changed', now: new Date().toISOString(), newest: theirs});
    await tab.getByRole('button', {name: 'Save'}).click();
    await tab.getByText('Not saved: the words changed').waitFor();
    assert.equal(sent[0].on, 3);
    // The refusal showed them: the next press stands on them.
    answer(200, {now: new Date().toISOString()});
    await tab.getByRole('button', {name: 'Save'}).click();
    await tab.getByRole('dialog').waitFor({state: 'detached'});
    assert.equal(sent[1].on, 4);
    assert.equal(sent[1].text, 'My own words.');
  }, /409/));

test('the window stays when the goal is accepted or ends elsewhere', () => {
  return at(`goals/${GIFT_ID}`, COMPUTER, async tab => {
    await tab.getByRole('button', {name: 'Reword'}).click();
    await tab.getByLabel('What should be true in the end').fill('Typed, not sent.');
    gift = {...proposedPage(), phase: 'open'};
    await tab.clock.runFor(4000);
    await tab.getByRole('button', {name: 'Save', exact: true}).waitFor();
    gift = {...proposedPage(), phase: 'dropped'};
    await tab.clock.runFor(4000);
    assert.equal(await tab.getByLabel('What should be true in the end').inputValue(), 'Typed, not sent.');
  });
});

test('the lead’s words about a close show when no task is left', () => {
  page = {...page, closing: {...closing(), left: []}};
  return at(goal, COMPUTER, async tab => {
    await tab.getByText('It is nicer to have', {exact: false}).waitFor();
    assert.equal(await tab.getByText('You can open it again later.').count(), 0);
  });
});


test('a goal whose lead is gone promises the lead nothing, and says the coordinator was told', () => {
  page = {...page, lead: {...page.lead!, gone: true}};
  return at(goal, COMPUTER, async (tab, _sent, answer) => {
    await tab.getByRole('button', {name: 'Change', exact: true}).click();
    await tab.getByRole('menuitem', {name: 'Reword'}).click();
    await tab.getByLabel('What should be true in the end').fill('My own words.');
    assert.equal(await tab.getByText('the lead is told', {exact: false}).count(), 0);
    answer(200, {now: new Date().toISOString(), said: 'coordinator'});
    await tab.getByRole('button', {name: 'Save'}).click();
    await tab.getByText('The coordinator was told').first().waitFor();
  });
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

for (const [name, size] of [['a computer', COMPUTER], ['a phone', PHONE]] as const) {
  test(`the Inbox shows the goals that wait and a lead's new one, which is accepted, on ${name}`, () =>
    at('inbox', size, async (tab, sent) => {
      board.goals!.waiting = [
        {kind: 'close', goal: {id: CHECKOUT, text: WORDS}, by: agent('checkout-lead')},
        {kind: 'wait', goal: {id: GIFT_ID, text: GIFT}, what: 'Check addresses in Ireland', pr: {number: 221, url: 'https://example.test/pr/221'}, since: new Date(Date.now() - 3 * 86_400_000).toISOString()},
      ];
      board.goals!.fresh = [{id: 'goal:sold-out', project: 'storefront', text: 'Nobody orders a thing we do not have.', known: 'For four weeks no order is cancelled for it.', version: 1, by: agent('stock-lead'), at: new Date(Date.now() - 12 * 60_000).toISOString()}];
      await tab.getByText(/Goals that wait for you \d/).waitFor();
      await tab.getByText('New goals, written by a lead 1').waitFor();
      await fits(tab);
      await tab.getByRole('button', {name: 'Accept', exact: true}).click();
      await until(tab, () => sent.length === 1);
      assert.equal(sent[0].do, 'accept');
      assert.equal(sent[0].goal, 'goal:sold-out');
    }));
}

test('a phone’s bar has Goals and the coordinator where the hub sends goals, and Agents is in More', () =>
  at('goals', PHONE, async tab => {
    const bar = tab.getByRole('navigation', {name: 'Views'});
    for (const name of [/^Inbox/, 'Goals', 'Coordinator', 'Panes', 'More']) await bar.getByRole('link', {name}).waitFor();
    assert.equal(await bar.getByRole('link', {name: 'Agents'}).count(), 0);
    await bar.getByRole('link', {name: 'More'}).click();
    await tab.getByRole('link', {name: /Agents/}).waitFor();
  }));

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

for (const [name, size] of [['a computer', COMPUTER], ['a phone', PHONE]] as const) {
  test(`proposed goals are one line of the Inbox that leads to Goals, on ${name}`, () =>
    at('inbox', size, async tab => {
      // Nothing else in it: the line alone keeps the prompt away, as a new goal does.
      board = {...board, inbox: []};
      board.goals!.counts.proposed = 3;
      await tab.getByRole('link', {name: '3 proposed goals wait for your yes'}).waitFor();
      await tab.getByRole('button', {name: /Start new/}).waitFor();
      assert.equal(await tab.getByText('Nothing is waiting for you', {exact: false}).count(), 0);
      await fits(tab);
      board.goals!.counts.proposed = 1;
      await tab.getByRole('link', {name: '1 proposed goal waits for your yes'}).click();
      await tab.getByRole('heading', {name: 'Goals'}).first().waitFor();
    }));
}

const UNREAD = 'the decisions cannot be read: expected ident at line 1 column 2';
for (const [name, size] of [['a computer', COMPUTER], ['a phone', PHONE]] as const) {
  test(`decisions that cannot be read are said on the goal’s page, on ${name}`, () =>
    at(goal, size, async tab => {
      page = {...goalPage(), decisions: undefined, decisionsAll: undefined, decisionsFailed: UNREAD};
      await tab.getByText(UNREAD).waitFor();
      await tab.getByRole('heading', {name: 'Decisions'}).waitFor();
      await fits(tab);
    }));

  test(`decisions that cannot be read are one quiet line of the Inbox, on ${name}`, () =>
    at('inbox', size, async tab => {
      // Nothing else in it: the line keeps the prompt away, and counts nowhere.
      board = {...board, inbox: []};
      board.goals = {...board.goals!, waiting: [], fresh: [], noted: [], inbox: 0, decisionsFailed: UNREAD};
      await tab.getByText(UNREAD).waitFor();
      await tab.getByRole('button', {name: /Start new/}).waitFor();
      assert.equal(await tab.getByText('Nothing is waiting for you', {exact: false}).count(), 0);
      assert.equal(await tab.getByText('No questions for you', {exact: false}).count(), 0);
      await fits(tab);
    }));
}

test('the Inbox counts no question where only a goal waits', () =>
  at('inbox', COMPUTER, async tab => {
    board = {...board, inbox: []};
    board.goals!.waiting = [{kind: 'close', goal: {id: CHECKOUT, text: WORDS}, by: agent('checkout-lead')}];
    await tab.getByText('1 thing on goals waits for you.').waitFor();
    // With only goals in it, the Inbox has no prompt field: Start new is how something is started.
    await tab.getByRole('button', {name: /Start new/}).click();
    await tab.getByRole('dialog').waitFor();
  }));

for (const [name, size] of [['a computer', COMPUTER], ['a phone', PHONE]] as const) {
  test(`a project’s decisions: struck out, taken back, and a comment made a decision, on ${name}`, () =>
    at('goals', size, async (tab, sent) => {
      await tab.getByRole('link', {name: 'Decisions: 2 open, 13 made'}).click();
      await tab.getByRole('heading', {name: 'Decisions', exact: true}).waitFor();
      await tab.getByText('2 open, 13 made, 1 struck out. All goals of storefront.').waitFor();
      await tab.getByText('Is this goal reached?').waitFor();
      await tab.getByText('No goal: for all of storefront').waitFor();
      await tab.getByText('1 older').click();
      await tab.getByRole('button', {name: 'Show the earlier words'}).click();
      await tab.getByText('“No.”').waitFor();
      await fits(tab);
      await tab.getByRole('button', {name: 'Strike out'}).first().click();
      await until(tab, () => sent.length === 1);
      assert.deepEqual(without(sent[0]), {do: 'strike', note: 'd1'});
      await tab.getByRole('button', {name: 'Undo', exact: true}).click();
      await until(tab, () => sent.length === 2);
      assert.deepEqual(without(sent[1]), {do: 'undo', strike: 's1'});
      await tab.getByRole('button', {name: 'Show them'}).first().click();
      await tab.getByRole('button', {name: 'It is a decision'}).click();
      await until(tab, () => sent.length === 3);
      assert.deepEqual(without(sent[2]), {do: 'is-decision', answer: 'c1'});
      // The leads' answers name nobody, and are not said to be the person's.
      await tab.getByRole('button', {name: 'Show them'}).click();
      await tab.getByText('Answered by checkout-lead', {exact: false}).waitFor();
      await fits(tab);
      await tab.getByPlaceholder('Filter').fill('holidays');
      await tab.getByText('0 open, 1 made, 0 struck out with “holidays”.', {exact: false}).waitFor();
    }));
}

test('while the hub reads its book, no number is drawn and the page says the hub’s words', () =>
  at('goals', COMPUTER, async tab => {
    for (const p of board.goals!.projects) delete p.decisions.made;
    await tab.route('**/board/goals/decisions*', route => route.fulfill({status: 503, json: {error: 'reading the log'}}));
    await tab.getByRole('link', {name: 'Decisions: 2 open', exact: true}).click();
    await tab.getByText('The hub says: reading the log. Asking again.').first().waitFor();
  }, /503/));

test('the leads’ answers the hub refuses are said in its words, not waited for without end', () =>
  at('goals', COMPUTER, async tab => {
    await tab.route('**/board/goals/decisions*', route => (route.request().url().includes('who=leads') ? route.fulfill({status: 503, json: {error: 'reading the log'}}) : route.fallback()));
    await tab.getByRole('link', {name: 'Decisions: 2 open, 13 made'}).click();
    await tab.getByRole('button', {name: 'Show them'}).last().click();
    await tab.getByText('The hub says: reading the log. Asking again.').first().waitFor();
  }, /503/));

test('the Inbox’s lines of what was written down are struck out or cleared', () =>
  at('inbox', COMPUTER, async (tab, sent) => {
    board.goals!.noted = [{id: 'n1', words: 'Keep paying by invoice, but only for firms.', project: 'storefront', goal: {id: CHECKOUT, text: WORDS}, by: agent('checkout-lead'), said: 'chat', at: new Date().toISOString()}];
    await tab.getByText('Written down as said by you 1').waitFor();
    await tab.getByRole('button', {name: 'Strike out'}).click();
    await until(tab, () => sent.length === 1);
    await tab.getByRole('button', {name: 'Clear from the list: Keep paying by invoice, but only for firms.'}).click();
    await until(tab, () => sent.length === 2);
    assert.deepEqual(sent.map(without), [{do: 'strike', note: 'n1'}, {do: 'clear', note: 'n1'}]);
    await fits(tab);
  }));

test('a goal’s page has its newest decisions and the way to all of them', () =>
  at(goal, COMPUTER, async tab => {
    await tab.getByText('“Keep paying by invoice, but only for firms.”').waitFor();
    await tab.getByRole('link', {name: 'All 7'}).click();
    await tab.getByRole('heading', {name: 'Decisions', exact: true}).waitFor();
  }));
