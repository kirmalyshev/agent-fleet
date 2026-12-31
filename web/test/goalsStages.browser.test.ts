// A goal's stages on its page (#3035): what each press sends, and what a pause leaves.
import assert from 'node:assert/strict';
import {beforeEach, test} from 'node:test';
import type {Course} from '../src/goals.ts';
import {CHECKOUT, goalPage, proposedPage, withGoals} from './goalsFixture.ts';
import {COMPUTER, PHONE, fits, goal, goalsHub, until, without} from './goalsHub.ts';

const board = withGoals();
let page = goalPage();
const gift = proposedPage();
const {at} = goalsHub(() => ({board, page, gift}));

const interview: Course = {
  state: 'active',
  at: {
    stage: 'interview',
    round: {
      id: 'R1',
      number: 1,
      questions: [
        {q: 1, title: 'Who can send a gift?', text: 'With or without an account.', options: ['Everyone', 'Only with an account'], recommended: ['Everyone']},
        {q: 2, title: 'What does it cost?', text: 'For the buyer.', recommended: ['Nothing more'], facts: 'the basket has room'},
        {q: 3, title: 'How do we know?', text: 'One sign of it.', recommended: ['A test gift arrives']},
      ],
    },
  },
};
const summary: Course = {state: 'active', at: {stage: 'summary', id: 'S1', means: 'Anyone can send a gift.', reached_when: 'A gift arrives.', form: 'One field.', not_wanted: 'No new page.', risks: 'No returns.'}};

beforeEach(() => {
  page = goalPage();
  delete board.given;
});

for (const options of [PHONE, COMPUTER]) {
  const {width} = options.viewport;
  const via = width === 390 ? 'phone' : 'board';
  test(`a round at ${width} px: an answer, and the rest as recommended leaves what was typed`, () => {
    page = {...goalPage(), course: interview};
    return at(goal, options, async (tab, sent) => {
      await tab.getByText('Looked up: the basket has room').waitFor();
      await fits(tab);
      await tab.getByLabel('Or answer in your own words').nth(2).fill('when I see it');
      // Questions 1 and 2 are untouched.
      await tab.getByText('Answers the 2 open questions. What you have not sent stays.').first().waitFor();
      await tab.getByRole('button', {name: 'All as recommended'}).first().click();
      await until(tab, () => sent.length === 1);
      assert.deepEqual(without(sent[0]!), {do: 'round', goal: CHECKOUT, round: 'R1', via, answers: [{q: 1, as_recommended: true}, {q: 2, as_recommended: true}]});
    });
  });
}

test('a picked option goes with Send, not before', () => {
  page = {...goalPage(), course: interview};
  return at(goal, COMPUTER, async (tab, sent) => {
    await tab.getByRole('button', {name: 'Everyone (recommended)'}).click();
    assert.equal(sent.length, 0);
    await tab.getByRole('button', {name: 'Send answer 1'}).click();
    await until(tab, () => sent.length === 1);
    assert.deepEqual(without(sent[0]!), {do: 'round', goal: CHECKOUT, round: 'R1', via: 'board', answers: [{q: 1, picked: ['Everyone']}]});
  });
});

test('the summary: not yet with words, or yes', () => {
  page = {...goalPage(), course: summary};
  return at(goal, COMPUTER, async (tab, sent, answer) => {
    await tab.getByText('No new page.').waitFor();
    answer(409, {error: 'there is no summary to say yes to'});
    await tab.getByRole('button', {name: 'Yes, that is it'}).click();
    await tab.getByText(/there is no summary/).waitFor();
    assert.deepEqual(without(sent[0]!), {do: 'understood', goal: CHECKOUT, summary: 'S1'});
    await tab.getByRole('button', {name: 'Not yet'}).click();
    await tab.getByLabel('What is not right yet?').fill('the price');
    await tab.getByRole('button', {name: 'Send my words on the summary'}).click();
    await until(tab, () => sent.length === 2);
    assert.deepEqual(without(sent[1]!), {do: 'not-understood', goal: CHECKOUT, summary: 'S1', words: 'the price', via: 'board'});
  }, /409/);
});

test('a paused goal calls for no answer, only for its end', () => {
  page = {...goalPage(), course: {state: 'paused', at: interview.at, by: 'human:board', why: 'the bank', ends: 'its word'}};
  return at(goal, PHONE, async (tab, sent) => {
    await tab.getByText('Paused by you: the bank').waitFor();
    assert.equal(await tab.getByRole('button', {name: 'All as recommended'}).count(), 0);
    await fits(tab);
    await tab.getByRole('button', {name: 'Resume'}).click();
    await until(tab, () => sent.length === 1);
    assert.deepEqual(without(sent[0]!), {do: 'stages', goal: CHECKOUT, act: 'resume'});
  });
});

test('Change offers only the moves of where the goal stands', () => {
  page = {...goalPage(), stages: true, course: interview};
  return at(goal, COMPUTER, async (tab, sent) => {
    await tab.getByRole('button', {name: 'Change'}).first().click();
    await tab.getByRole('menuitem', {name: 'Start without questions'}).waitFor();
    assert.equal(await tab.getByRole('menuitem', {name: 'Ask me first'}).count(), 0);
    await tab.getByRole('menuitem', {name: 'Pause'}).click();
    const press = tab.getByRole('dialog').getByRole('button', {name: 'Pause'});
    assert.equal(await press.isDisabled(), true);
    await tab.getByLabel('Why', {exact: true}).fill('the bank');
    await tab.getByLabel('What ends the pause').fill('its word');
    await press.click();
    await until(tab, () => sent.length === 1);
    assert.deepEqual(without(sent[0]!), {do: 'stages', goal: CHECKOUT, act: 'pause', why: 'the bank', ends: 'its word'});
  });
});

test('before the lead has asked, the page says that nothing starts yet', () => {
  page = {...goalPage(), course: {state: 'active', at: {stage: 'placed'}}};
  return at(goal, PHONE, async tab => {
    await tab.getByText('Nothing new starts before your yes.', {exact: false}).waitFor();
    await fits(tab);
  });
});

for (const options of [PHONE, COMPUTER]) {
  test(`Start new at ${options.viewport.width} px sends a goal that begins with no questions`, () => {
    board.given = {stages: true, coordinator: 'agent:h/s/root', sent: []};
    // The Inbox: a phone has no Start new on a goal's page.
    return at('inbox', options, async tab => {
      const bodies: {text: string; without_questions?: boolean}[] = [];
      await tab.route('**/board/task', route => {
        bodies.push(route.request().postDataJSON());
        return route.fulfill({json: {id: 'T1', duplicate: false}});
      });
      await tab.getByRole('button', {name: 'Start new'}).first().click();
      await tab.getByText('A goal begins with questions to you.').waitFor();
      const skip = tab.getByRole('button', {name: 'Start without questions'});
      assert.equal(await skip.isDisabled(), true);
      await tab.getByRole('dialog').getByRole('textbox').fill('The basket shows the delivery price.');
      await skip.click();
      await until(tab, () => bodies.length === 1);
      assert.equal(bodies[0]!.without_questions, true);
      await tab.getByRole('dialog').waitFor({state: 'detached'});
    });
  });
}

test('the coordinator is called that, and a paused goal says why it has no task', () => {
  page = {...goalPage(), tasks: [], course: {state: 'paused', at: {stage: 'placed'}, by: 'coordinator', why: 'the bank', ends: 'its word'}};
  return at(goal, COMPUTER, async tab => {
    await tab.getByText('Paused by the coordinator: the bank').waitFor();
    await tab.getByText('Paused: no new tasks.', {exact: true}).waitFor();
  });
});

test('a goal with no task says before the yes when tasks come', () => {
  page = {...goalPage(), tasks: [], course: summary};
  return at(goal, COMPUTER, async tab => void (await tab.getByText('Tasks come after your yes.', {exact: true}).waitFor()));
});
