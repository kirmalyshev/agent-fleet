// A goal's stages on its page (#3035): what each press sends, and what a pause leaves.
import assert from 'node:assert/strict';
import {beforeEach, test} from 'node:test';
import type {Page} from 'playwright';
import type {Course, Stage} from '../src/goals.ts';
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

const eventually = async (tab: Page, is: () => Promise<boolean>) => {
  for (let i = 0; !(await is()) && i < 200; i++) await tab.waitForTimeout(100);
  assert.ok(await is());
};

/** The hub's page follows each press, as it does: the tab is not opened again. */
const following = (tab: Page, after: (body: Record<string, unknown>) => Course) =>
  tab.route('**/board/goals', route => {
    page = {...page, course: after(route.request().postDataJSON() as Record<string, unknown>)};
    return route.fallback();
  });

test('one round takes every answer, with the tab open', {timeout: 45_000}, () => {
  page = {...goalPage(), course: interview};
  return at(goal, COMPUTER, async (tab, sent) => {
    const round = (interview as {at: Extract<Stage, {stage: 'interview'}>}).at.round!;
    let given: NonNullable<typeof round.answers> = [];
    await following(tab, body => {
      const answers = body.answers as (typeof given)[number]['answer'][];
      given = [...given.filter(g => !answers.some(a => a.q === g.answer.q)), ...answers.map(answer => ({answer, via: 'board' as const, by: 'human:board', at: new Date().toISOString()}))];
      return {state: 'active', at: {stage: 'interview', round: {...round, answers: given}}};
    });
    await tab.getByRole('button', {name: 'Everyone (recommended)'}).click();
    await tab.getByRole('button', {name: 'Send answer 1'}).click();
    await tab.getByText('1 of 3 answered', {exact: false}).waitFor();
    await tab.locator('[data-question="2"]').getByLabel('Or answer in your own words').fill('Two euros');
    await tab.getByRole('button', {name: 'Send answer 2'}).click();
    await tab.getByText('2 of 3 answered', {exact: false}).waitFor();
    await tab.locator('[data-question="1"]').getByRole('button', {name: 'Change'}).click();
    await tab.getByRole('button', {name: 'Only with an account'}).click();
    await tab.getByRole('button', {name: 'Send answer 1'}).click();
    await tab.getByText('Only with an account', {exact: true}).waitFor();
    await tab.getByRole('button', {name: 'All as recommended'}).first().click();
    await tab.getByText('3 of 3 answered', {exact: false}).waitFor();
    assert.equal(sent.length, 4);
  });
});

test('a pause ends a second time too', {timeout: 45_000}, () => {
  page = {...goalPage(), stages: true, course: {state: 'paused', at: {stage: 'placed'}, by: 'human:board', why: 'the bank', ends: 'its word'}};
  return at(goal, COMPUTER, async (tab, sent) => {
    await following(tab, body => body.act === 'pause'
      ? {state: 'paused', at: {stage: 'placed'}, by: 'human:board', why: 'the bank again', ends: 'its word'}
      : {state: 'active', at: {stage: 'placed'}});
    await tab.getByRole('button', {name: 'Resume'}).click();
    await tab.getByText('Nothing new starts before your yes.', {exact: false}).waitFor();
    await tab.getByRole('button', {name: 'Change'}).first().click();
    await tab.getByRole('menuitem', {name: 'Pause'}).click();
    await tab.getByLabel('Why', {exact: true}).fill('the bank again');
    await tab.getByLabel('What ends the pause').fill('its word');
    await tab.getByRole('dialog').getByRole('button', {name: 'Pause'}).click();
    await tab.getByText('Paused by you: the bank again').waitFor();
    await tab.getByRole('button', {name: 'Resume'}).click();
    await tab.getByText('Nothing new starts before your yes.', {exact: false}).waitFor();
    assert.equal(sent.length, 3);
  });
});

test('a refused answer keeps what was ticked and typed', () => {
  page = {...goalPage(), course: interview};
  return at(goal, COMPUTER, async (tab, _sent, answer) => {
    answer(409, {error: 'the round is over'});
    const option = tab.getByRole('button', {name: 'Everyone (recommended)'});
    const words = tab.locator('[data-question="1"]').getByLabel('Or answer in your own words');
    await option.click();
    await words.fill('and guests');
    await tab.getByRole('button', {name: 'Send answer 1'}).click();
    await tab.getByText(/the round is over/).waitFor();
    assert.equal(await words.inputValue(), 'and guests');
    assert.equal(await option.getAttribute('aria-pressed'), 'true');
  }, /409/);
});

test('a goal that asks to be closed offers no move of its stages', () => {
  page = {...goalPage(), phase: 'closing', stages: true, course: interview};
  return at(goal, COMPUTER, async tab => {
    await tab.getByRole('button', {name: 'Change'}).first().click();
    await tab.getByRole('menuitem', {name: 'Close it myself'}).waitFor();
    assert.equal(await tab.getByRole('menuitem', {name: 'Pause'}).count(), 0);
    assert.equal(await tab.getByRole('button', {name: 'All as recommended'}).count(), 0);
  });
});

test('Send after a failed Start without questions is another press', () => {
  board.given = {stages: true, coordinator: 'agent:h/s/root', sent: []};
  return at('inbox', COMPUTER, async tab => {
    const bodies: {press: string; without_questions?: boolean}[] = [];
    await tab.route('**/board/task', route => {
      bodies.push(route.request().postDataJSON());
      return route.fulfill({status: 500, json: {error: 'the line was cut'}});
    });
    await tab.getByRole('button', {name: 'Start new'}).first().click();
    const field = tab.getByRole('dialog').getByRole('textbox');
    await field.fill('The basket shows the delivery price.');
    await tab.getByRole('button', {name: 'Start without questions'}).click();
    await tab.getByText(/the line was cut/).first().waitFor();
    await field.press('Control+Enter');
    await until(tab, () => bodies.length === 2);
    assert.equal(bodies[1]!.without_questions, undefined);
    assert.notEqual(bodies[1]!.press, bodies[0]!.press);
  }, /500/);
});

test('Try again in a round sends the words typed last', () => {
  page = {...goalPage(), course: interview};
  return at(goal, COMPUTER, async (tab, sent, answer) => {
    answer(500, {error: 'the line was cut'});
    const words = tab.locator('[data-question="2"]').getByLabel('Or answer in your own words');
    await words.fill('Two euros');
    await tab.getByRole('button', {name: 'Send answer 2'}).click();
    await tab.getByText(/the line was cut/).waitFor();
    await words.fill('Three euros');
    answer(200, {now: new Date().toISOString()});
    await tab.getByRole('button', {name: 'Try again'}).click();
    await until(tab, () => sent.length === 2);
    assert.deepEqual(without(sent[1]!), {do: 'round', goal: CHECKOUT, round: 'R1', via: 'board', answers: [{q: 2, words: 'Three euros'}]});
    await eventually(tab, async () => (await words.inputValue()) === '');
  }, /500/);
});

test('Try again in Not yet sends the words typed last', () => {
  page = {...goalPage(), course: summary};
  return at(goal, COMPUTER, async (tab, sent, answer) => {
    answer(500, {error: 'the line was cut'});
    await tab.getByRole('button', {name: 'Not yet'}).click();
    const words = tab.getByLabel('What is not right yet?');
    await words.fill('the price');
    await tab.getByRole('button', {name: 'Send my words on the summary'}).click();
    await tab.getByText(/the line was cut/).waitFor();
    await words.fill('the price and the date');
    answer(200, {now: new Date().toISOString()});
    await tab.getByRole('button', {name: 'Try again'}).click();
    await until(tab, () => sent.length === 2);
    assert.equal((sent[1] as {words: string}).words, 'the price and the date');
    await eventually(tab, async () => (await words.inputValue()) === '');
  }, /500/);
});

/** A resume and a new pause between two looks: the page never saw the goal active. */
test('a new pause can be ended, though the page saw no resume', {timeout: 45_000}, () => {
  const pause = (since: string): Course => ({state: 'paused', at: {stage: 'placed'}, by: 'human:board', why: 'the bank', ends: 'its word', since});
  page = {...goalPage(), course: pause('2030-01-01T10:00:00Z')};
  return at(goal, COMPUTER, async (tab, sent) => {
    await following(tab, () => pause('2030-01-01T11:00:00Z'));
    await tab.getByRole('button', {name: 'Resume'}).click();
    await until(tab, () => sent.length === 1);
    await eventually(tab, async () => !(await tab.getByRole('button', {name: 'Resume'}).isDisabled()));
    await tab.getByRole('button', {name: 'Resume'}).click();
    await until(tab, () => sent.length === 2);
  });
});

// The page looks at the board again only every few seconds.
test('a paused goal stands in the list in the plain colour, and the line over it counts it', {timeout: 45_000}, () => {
  const kept = board.goals!;
  return at('goals', COMPUTER, async tab => {
    const rows = kept.rows.map((r, i) => (i === 1 ? {...r, holds: {line: 'paused' as const, text: 'Paused by you', since: new Date().toISOString(), rest: 'the bank'}} : r));
    board.goals = {...kept, rows, sums: {goals: 12, moving: 6, waiting: 3, stuck: 2, paused: 1}};
    try {
      await tab.getByText('12 goals: 6 move, 3 wait for you, 2 stuck, 1 paused.').waitFor({timeout: 30_000});
      const line = tab.getByText(/^Paused by you, .*: the bank$/);
      const moves = tab.getByText('3 finished since yesterday').first();
      const colour = (e: Element) => getComputedStyle(e).color;
      assert.equal(await line.evaluate(colour), await moves.evaluate(colour));
    } finally {
      board.goals = kept;
    }
  });
});

test('Try again after All as recommended leaves out what was typed since', () => {
  page = {...goalPage(), course: interview};
  return at(goal, COMPUTER, async (tab, sent, answer) => {
    answer(500, {error: 'the line was cut'});
    await tab.getByRole('button', {name: 'All as recommended'}).first().click();
    await tab.getByText(/the line was cut/).waitFor();
    const words = tab.locator('[data-question="2"]').getByLabel('Or answer in your own words');
    await words.fill('Two euros');
    answer(200, {now: new Date().toISOString()});
    await tab.getByRole('button', {name: 'Try again'}).click();
    await until(tab, () => sent.length === 2);
    assert.deepEqual((sent[1] as {answers: unknown}).answers, [{q: 1, as_recommended: true}, {q: 3, as_recommended: true}]);
    await tab.waitForTimeout(500);
    assert.equal(await words.inputValue(), 'Two euros');
  }, /500/);
});
