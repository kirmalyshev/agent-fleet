// What a person does on the Goals tab (#2166): the press the hub
// gets, and what a failed, repeated or double one does.
import assert from 'node:assert/strict';
import {beforeEach, test} from 'node:test';
import type {Page} from 'playwright';
import type {Board} from '../src/board.ts';
import {change, CHECKOUT, closing, GIFT, GIFT_ID, goalPage, proposedPage, withGoals, WORDS} from './goalsFixture.ts';
import {COMPUTER, PHONE, fits, goal, goalsHub, until, without} from './goalsHub.ts';

let board: Board = withGoals();
let page = goalPage();
let gift = proposedPage();
const {at, open} = goalsHub(() => ({board, page, gift}));
beforeEach(() => {
  board = withGoals();
  page = goalPage();
  gift = proposedPage();
});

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

test('“Not a goal” whose reply was lost: once the hub shows that it holds it, Undo is there (#2714)', () =>
  at(proposed, COMPUTER, async (tab, _sent, answer) => {
    answer(500, {error: 'the reply was lost'});
    await tab.getByRole('button', {name: 'Not a goal'}).click();
    await tab.getByText('Not saved: the reply was lost').waitFor();
    board = holding(true);
    await tab.clock.runFor(4000);
    await tab.getByRole('button', {name: 'Undo'}).waitFor();
    assert.equal(await tab.getByText('Not saved', {exact: false}).count(), 0);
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

// Words typed beside a goal or a note are kept as a card's draft is (#2724).
const reword = async (tab: Page) => {
  await tab.getByRole('button', {name: 'Change', exact: true}).click();
  await tab.getByRole('menuitem', {name: 'Reword'}).click();
};
const holds = async (tab: Page, label: string) => tab.getByLabel(label).inputValue();
/** Waits for the hub's answer to have been taken in: the request alone says nothing of it. */
const forgotten = (tab: Page, words: string) => tab.waitForFunction(words => !localStorage.getItem('agent-fleet-inbox-cards')?.includes(words), words);

test('the words of a reword are there after a reload, until Cancel or a save the hub took (#2724)', () =>
  at(goal, COMPUTER, async (tab, sent) => {
    await reword(tab);
    await tab.getByLabel('What should be true in the end').fill('Pay by invoice too.');
    await tab.getByLabel('How we will know it').fill('In under a minute.');
    await tab.getByLabel('Why (you can leave it empty)').fill('Faster');
    const before = tab.getByText('Your words from before, not saved');
    assert.equal(await before.count(), 0, 'what is typed now is not from before');
    await tab.reload();
    await reword(tab);
    assert.equal(await holds(tab, 'What should be true in the end'), 'Pay by invoice too.');
    assert.equal(await holds(tab, 'How we will know it'), 'In under a minute.');
    assert.equal(await holds(tab, 'Why (you can leave it empty)'), 'Faster');
    assert.equal(sent.length, 0, 'nothing is sent by itself');
    await before.waitFor();
    await tab.getByRole('button', {name: 'Cancel'}).click();
    await reword(tab);
    assert.equal(await before.count(), 0);
    assert.equal(await holds(tab, 'What should be true in the end'), WORDS);
    await tab.getByLabel('How we will know it').fill('At once.');
    await tab.getByRole('button', {name: 'Save'}).click();
    await tab.getByRole('dialog').waitFor({state: 'detached'});
    await reword(tab);
    assert.notEqual(await holds(tab, 'How we will know it'), 'At once.');
  }));

test('a reword kept from an older version says that the goal has moved on (#2724)', () =>
  at(goal, COMPUTER, async (tab, sent) => {
    await reword(tab);
    await tab.getByLabel('What should be true in the end').fill('Pay by invoice too.');
    page = {...page, words: {...page.words, version: 4, text: 'Somebody else’s words.'}};
    await tab.reload();
    await reword(tab);
    await tab.getByText('New words came while you wrote: version 4').waitFor();
    assert.equal(await holds(tab, 'What should be true in the end'), 'Pay by invoice too.');
    await tab.getByRole('button', {name: 'Save'}).click();
    await until(tab, () => sent.length === 1);
    assert.equal(sent[0].on, 3);
  }));

for (const [open, label, send] of [
  ['No, keep it…', 'Why not?', 'change-no'],
  ['Not yet…', 'What is missing?', 'not-yet'],
] as const) {
  test(`the words of “${label}” are there after a reload, and gone once the hub took them (#2724)`, () => {
    page = {...page, change: change(), closing: closing()};
    return at(goal, COMPUTER, async (tab, sent) => {
      await tab.getByRole('button', {name: open}).click();
      await tab.getByLabel(label).fill('Both stores.');
      await tab.reload();
      assert.equal(await holds(tab, label), 'Both stores.');
      assert.equal(sent.length, 0, 'nothing is sent by itself');
      await tab.getByRole('button', {name: 'Send to the lead'}).click();
      await until(tab, () => sent.length === 1);
      assert.equal(sent[0].do, send);
      await forgotten(tab, 'Both stores.');
      await tab.reload();
      await tab.getByRole('button', {name: open}).click();
      assert.equal(await holds(tab, label), '');
    });
  });
}

test('what is right, typed under a withdrawn note, is there after a reload (#2724)', () => {
  const struck = {id: 'n-one', words: 'words one', project: 'storefront', by: 'agent:studio/acme/checkout-lead', said: 'chat' as const, at: new Date().toISOString(), struck: 's1', canUndo: false};
  board = {...board, goals: {...board.goals!, noted: [struck], notedAll: 1}};
  const label = 'Tell checkout-lead what is right (if you like)';
  return at('goals', COMPUTER, async (tab, sent) => {
    await tab.getByRole('button', {name: 'Say what is right'}).click();
    await tab.getByLabel(label).fill('Only for firms.');
    await tab.reload();
    assert.equal(await holds(tab, label), 'Only for firms.');
    assert.deepEqual(sent.filter(s => s.do === 'tell'), []);
    await tab.getByRole('button', {name: 'Tell', exact: true}).click();
    await until(tab, () => sent.some(s => s.do === 'tell'));
    await forgotten(tab, 'Only for firms.');
    await tab.reload();
    await tab.getByRole('button', {name: 'Say what is right'}).waitFor();
  });
});
