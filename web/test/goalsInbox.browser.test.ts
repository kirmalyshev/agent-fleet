// What goals put in the Inbox and the bar, and the decisions written down (#2166).
import assert from 'node:assert/strict';
import {beforeEach, test} from 'node:test';
import type {Board} from '../src/board.ts';
import {agent, CHECKOUT, GIFT, GIFT_ID, goalPage, proposedPage, withGoals, WORDS} from './goalsFixture.ts';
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
      await tab.getByRole('button', {name: 'Yes, start', exact: true}).click();
      await until(tab, () => sent.length === 1);
      assert.equal(sent[0].do, 'accept');
      assert.equal(sent[0].goal, 'goal:sold-out');
    }));
}

test('a phone’s bar has Goals and the coordinator, and Agents is in More', () =>
  at('goals', PHONE, async tab => {
    const bar = tab.getByRole('navigation', {name: 'Views'});
    for (const name of [/^Inbox/, 'Goals', 'Coordinator', 'Panes', 'More']) await bar.getByRole('link', {name}).waitFor();
    assert.equal(await bar.getByRole('link', {name: 'Agents'}).count(), 0);
    await bar.getByRole('link', {name: 'More'}).click();
    await tab.getByRole('link', {name: /Agents/}).waitFor();
  }));

for (const [name, size] of [['a computer', COMPUTER], ['a phone', PHONE]] as const) {
  test(`proposed goals are one line of the Inbox that leads to Goals, on ${name}`, () =>
    at('inbox', size, async tab => {
      // Nothing else in it: the line alone keeps the prompt away, as a new goal does.
      board = {...board, inbox: []};
      board.goals!.counts.proposed = 3;
      await tab.getByRole('link', {name: '3 new goals wait for your yes'}).waitFor();
      await tab.getByRole('button', {name: /Start new/}).waitFor();
      assert.equal(await tab.getByText('Nothing waits for you', {exact: false}).count(), 0);
      await fits(tab);
      board.goals!.counts.proposed = 1;
      await tab.getByRole('link', {name: '1 new goal waits for your yes'}).click();
      await tab.getByRole('heading', {name: 'Goals'}).first().waitFor();
    }));
}

for (const [name, size] of [['a computer', COMPUTER], ['a phone', PHONE]] as const) {
  test(`a proposed goal is a card of the Inbox where the hub sends it, on ${name}`, () =>
    at('inbox', size, async tab => {
      board = {...board, inbox: []};
      board.goals!.counts.proposed = 1;
      board.goals!.proposed = [{id: 'goal:orders', project: 'storefront', text: 'Orders reach the warehouse by themselves', known: 'every paid order is there within one minute.', version: 1, by: agent('orders-lead'), at: new Date().toISOString()}];
      if (name === 'a phone') {
        await tab.getByRole('link', {name: /New goal: Orders reach the warehouse/}).waitFor();
        await tab.getByText('Written by orders-lead · 0 min').waitFor();
      } else {
        await tab.getByRole('button', {name: 'Yes, start'}).waitFor();
        for (const words of ['New goal', 'Written by orders-lead.', 'Reached when:', 'What blocks work comes first.']) await tab.getByText(words).first().waitFor();
        for (const press of ['Reword', 'Not a goal']) await tab.getByRole('button', {name: press}).first().waitFor();
      }
      assert.equal(await tab.getByText('new goal waits for your yes', {exact: false}).count(), 0);
      await fits(tab);
    }));
}

test('the coordinator that does not answer is a card with a way to answer and to its pane', () =>
  at('inbox', COMPUTER, async tab => {
    board = {...board, inbox: []};
    board.goals!.unanswered = [{id: 'q9', by: agent('shop-lead'), to: agent('coordinator'), question: 'May two agents change the payment code at once?', since: new Date(Date.now() - 20 * 60_000).toISOString()}];
    for (const words of ['The coordinator does not answer', 'No answer for 20 min', 'asks it: “May two agents change the payment code at once?”']) await tab.getByText(words, {exact: false}).first().waitFor();
    await tab.getByRole('button', {name: 'Answer it yourself'}).click();
    await tab.getByText('Goes to shop-lead, who asked. coordinator is told, so the question is closed for it.').waitFor();
    await fits(tab);
  }));

test('a file alone answers in a lead’s place', () =>
  at('inbox', COMPUTER, async tab => {
    board = {...board, inbox: []};
    board.goals!.unanswered = [{id: 'q9', by: agent('shop-lead'), to: agent('coordinator'), question: 'May two agents?', since: new Date().toISOString()}];
    const posted: {answer: string; avoidable?: boolean}[] = [];
    await tab.route(/\/files\?name=/, route => route.fulfill({json: {file: 'a.txt', name: 'notes.txt', marker: '[file "notes.txt" af:a.txt]'}}));
    await tab.route('**/board/answer', route => (posted.push(route.request().postDataJSON()), route.fulfill({json: {}})));
    await tab.getByRole('button', {name: 'Answer it yourself'}).click();
    const chooser = tab.waitForEvent('filechooser');
    await tab.getByRole('button', {name: 'Add files'}).click();
    await tab.getByRole('menuitem', {name: 'Add photos & files'}).click();
    await (await chooser).setFiles({name: 'notes.txt', mimeType: 'text/plain', buffer: Buffer.from('words')});
    await tab.locator('[data-attached="done"]').waitFor();
    // A new board keeps what is in the field.
    await tab.clock.runFor(11_000);
    await tab.locator('[data-attached="done"]').waitFor();
    await tab.getByRole('button', {name: 'Send', exact: true}).click();
    await until(tab, () => posted.length === 1);
    assert.match(posted[0].answer, /notes\.txt/);
    // No tick was shown, so the hub is told nothing of it.
    assert.equal(posted[0].avoidable, undefined);
  }));

for (const what of ['a letter', 'a file'] as const) {
  test(`${what} in a lead’s place stays when a board came between the press and it`, () =>
    at('inbox', COMPUTER, async tab => {
      board = {...board, inbox: []};
      board.goals!.unanswered = [{id: 'q9', by: agent('shop-lead'), to: agent('coordinator'), question: 'May two agents?', since: new Date().toISOString()}];
      await tab.route(/\/files\?name=/, route => route.fulfill({json: {file: 'a.txt', name: 'notes.txt', marker: '[file "notes.txt" af:a.txt]'}}));
      await tab.getByRole('button', {name: 'Answer it yourself'}).click();
      await tab.clock.runFor(11_000);
      const field = tab.getByRole('textbox', {name: 'Your answer'});
      if (what === 'a letter') await field.pressSequentially('N');
      else {
        const chooser = tab.waitForEvent('filechooser');
        await tab.getByRole('button', {name: 'Add files'}).click();
        await tab.getByRole('menuitem', {name: 'Add photos & files'}).click();
        await (await chooser).setFiles({name: 'notes.txt', mimeType: 'text/plain', buffer: Buffer.from('words')});
        await tab.locator('[data-attached="done"]').waitFor();
      }
      await tab.clock.runFor(11_000);
      if (what === 'a letter') assert.equal(await field.evaluate((e: HTMLElement) => ((e as HTMLTextAreaElement).value ?? e.innerText).trim()), 'N');
      else await tab.locator('[data-attached="done"]').waitFor({timeout: 2000});
    }));
}

// React draws a new board first and reads it for the cards after a pause, and a key press may fall
// between the two (#3001). Here it always does: right after the drawing, before anything else runs.
for (const what of ['a letter', 'a file'] as const) {
  test(`${what} in a lead’s place stays when it comes between a board’s drawing and its reading`, () =>
    at('inbox', COMPUTER, async tab => {
      board = {...board, inbox: []};
      const ask = {id: 'q9', by: agent('shop-lead'), to: agent('coordinator'), question: 'May two agents?', since: new Date().toISOString()};
      board.goals!.unanswered = [ask];
      await tab.route(/\/files\?name=/, route => route.fulfill({json: {file: 'a.txt', name: 'notes.txt', marker: '[file "notes.txt" af:a.txt]'}}));
      await tab.getByRole('button', {name: 'Answer it yourself'}).click();
      const field = tab.getByRole('textbox', {name: 'Your answer'});
      await field.focus();
      // A board of before drops what the press alone made.
      await tab.clock.runFor(11_000);
      await field.evaluate((area, isLetter) => {
        const seen = new MutationObserver(() => {
          if (!document.body.innerText.includes('May three agents?')) return;
          seen.disconnect();
          document.body.dataset.put = 'yes';
          if (isLetter) return void document.execCommand('insertText', false, 'N');
          const picked = new DataTransfer();
          picked.items.add(new File(['words'], 'notes.txt', {type: 'text/plain'}));
          area.dispatchEvent(new ClipboardEvent('paste', {clipboardData: picked, bubbles: true, cancelable: true}));
        });
        seen.observe(document.body, {subtree: true, childList: true, characterData: true});
      }, what === 'a letter');
      board.goals!.unanswered = [{...ask, question: 'May three agents?'}];
      await tab.clock.runFor(4000);
      await tab.locator('[data-put="yes"]').waitFor();
      if (what === 'a letter') assert.equal(await field.inputValue(), 'N');
      else await tab.locator('[data-attached="done"]').waitFor({timeout: 2000});
      // And the next board keeps it.
      await tab.clock.runFor(11_000);
      if (what === 'a letter') assert.equal(await field.inputValue(), 'N');
      else await tab.locator('[data-attached="done"]').waitFor({timeout: 2000});
    }));
}

test('Cancel after Change shows the answer given in a lead’s place again', () =>
  at(goal, COMPUTER, async tab => {
    const ask = {by: agent('checkout-lead'), question: 'Keep the old address form?'};
    page = {...goalPage(), between: [{...ask, id: 'b1', to: agent('shop-lead'), since: new Date().toISOString()}]};
    board = {...board, inbox: [{id: 'b1', ask: ask as never, answer: {answer: 'Until spring'}}]};
    await tab.getByText('What the agents wrote to each other', {exact: false}).click();
    await tab.getByText('Until spring').first().waitFor();
    await tab.getByRole('button', {name: 'Change', exact: true}).last().click();
    await tab.getByRole('button', {name: 'Cancel', exact: true}).click();
    await tab.getByText('Until spring').first().waitFor({timeout: 2000});
    assert.equal(await tab.getByRole('button', {name: 'Answer it yourself'}).count(), 0);
  }));

test('a question the hub lists no more is not offered again after an Undo that came too late (#3114)', () =>
  at(goal, COMPUTER, async tab => {
    const ask = {by: agent('checkout-lead'), question: 'Keep the old address form?'};
    const between = {...goalPage(), between: [{...ask, id: 'b1', to: agent('shop-lead'), since: new Date().toISOString()}]};
    page = between;
    board = {...board, inbox: []};
    const until = () => new Date(Date.now() + 60_000).toISOString();
    await tab.route('**/board/answer', route => route.fulfill({json: {held: 'h1', until: until()}}));
    await tab.route('**/board/undo', route => route.fulfill({status: 409, json: {error: 'Already sent.', answer: 'Until spring'}}));
    await tab.getByText('What the agents wrote to each other', {exact: false}).click();
    await tab.getByRole('button', {name: 'Answer it yourself'}).click();
    const form = tab.locator('.astryx-card').filter({hasText: 'Goes to checkout-lead'}).last();
    await form.getByRole('textbox', {name: 'Your answer'}).fill('Until spring');
    await form.getByRole('button', {name: 'Send', exact: true}).click();
    board = {...board, inbox: [{id: 'b1', ask: ask as never, pending: {answer: 'Until spring', approve: false, held: 'h1', until: until()}}]};
    await tab.clock.runFor(4000);
    await tab.getByRole('button', {name: 'Undo'}).click();
    board = {...board, inbox: [{id: 'b1', ask: ask as never, answer: {answer: 'Until spring'}}]};
    await tab.clock.runFor(4000);
    await tab.getByText('Undo came too late', {exact: false}).first().waitFor();
    // Long over: neither the goal nor the board lists it.
    board = {...board, inbox: []};
    page = {...between, between: []};
    await tab.clock.runFor(11_000);
    await tab.getByRole('heading', {name: /Questions between the leads/}).waitFor({state: 'detached'});
    assert.equal(await tab.getByRole('button', {name: 'Answer it yourself'}).count(), 0);
  }, /status of 409/));

test('a change emptied on a goal’s page keeps its field while the person is in it, though the hub lists the card no more (#3114)', () =>
  at(goal, COMPUTER, async tab => {
    const ask = {by: agent('checkout-lead'), question: 'Keep the old address form?'};
    page = {...goalPage(), between: [{...ask, id: 'b1', to: agent('shop-lead'), since: new Date().toISOString()}]};
    board = {...board, inbox: [{id: 'b1', ask: ask as never, answer: {answer: 'Until spring'}}]};
    await tab.clock.runFor(11_000);
    await tab.getByText('What the agents wrote to each other', {exact: false}).click();
    await tab.locator('[data-card="b1"]').getByRole('button', {name: 'Change', exact: true}).click();
    const field = tab.locator('.astryx-card').filter({hasText: 'Goes to checkout-lead'}).last().getByRole('textbox', {name: 'Your answer'});
    await field.fill('Until summer');
    board = {...board, inbox: []};
    page = {...page, between: []};
    await tab.clock.runFor(11_000);
    await field.fill('');
    await tab.clock.runFor(11_000);
    await field.pressSequentially('anew');
    assert.equal(await field.inputValue(), 'anew');
    await field.fill('');
    await field.blur();
    await field.waitFor({state: 'detached'});
  }));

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
      assert.equal(await tab.getByText('Nothing waits for you', {exact: false}).count(), 0);
      assert.equal(await tab.getByText('No questions for you', {exact: false}).count(), 0);
      await fits(tab);
    }));
}

test('the Inbox counts no question where only a goal waits', () =>
  at('inbox', COMPUTER, async tab => {
    board = {...board, inbox: []};
    board.goals!.waiting = [{kind: 'close', goal: {id: CHECKOUT, text: WORDS}, by: agent('checkout-lead')}];
    await tab.getByText('What blocks work comes first.').waitFor();
    // With only goals in it, the Inbox has no prompt field: Start new is how something is started.
    await tab.getByRole('button', {name: /Start new/}).click();
    await tab.getByRole('dialog').waitFor();
  }));

for (const [name, size] of [['a computer', COMPUTER], ['a phone', PHONE]] as const) {
  test(`a project’s decisions: struck out, taken back, and a comment made a decision, on ${name}`, () =>
    at('goals', size, async (tab, sent) => {
      await tab.getByRole('link', {name: 'Decisions 13'}).click();
      await tab.getByRole('heading', {name: 'Decisions', exact: true}).waitFor();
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
      await tab.getByText('Is this goal reached?').waitFor({state: 'detached'});
    }));
}

test('while the hub reads its book, no number is drawn and the page says the hub’s words', () =>
  at('goals', COMPUTER, async tab => {
    for (const p of board.goals!.projects) delete p.decisions.made;
    await tab.route('**/board/goals/decisions*', route => route.fulfill({status: 503, json: {error: 'reading the log'}}));
    await tab.getByRole('link', {name: 'Decisions', exact: true}).first().click();
    await tab.getByText('The hub says: reading the log. Asking again.').first().waitFor();
  }, /503/));

test('the leads’ answers the hub refuses are said in its words, not waited for without end', () =>
  at('goals', COMPUTER, async tab => {
    await tab.route('**/board/goals/decisions*', route => (route.request().url().includes('who=leads') ? route.fulfill({status: 503, json: {error: 'reading the log'}}) : route.fallback()));
    await tab.getByRole('link', {name: 'Decisions 13'}).click();
    await tab.getByRole('button', {name: 'Show them'}).last().click();
    await tab.getByText('The hub says: reading the log. Asking again.').first().waitFor();
  }, /503/));

// One time for all: notes of equal time are drawn in the order given, and a later one would be first.
const NOTED_AT = new Date().toISOString();
const note = (id: string, words: string) => ({id, words, project: 'storefront', question: 'Pay by invoice: keep it?', task: {id: 'task:acme/storefront/41', title: 'Invoice payment', url: 'https://example.test/acme/storefront/41'}, by: agent('checkout-lead'), said: 'chat' as const, at: NOTED_AT, canUndo: false});

test('new notes are one quiet line of the Inbox, with nothing to press there', () =>
  at('inbox', COMPUTER, async tab => {
    board.goals = {...board.goals!, noted: [note('n1', 'keep it'), note('n2', 'drop it')], notedAll: 5};
    await tab.getByText('Your leads noted 2 new things you said.').waitFor();
    assert.equal(await tab.getByRole('button', {name: 'That is wrong'}).count(), 0);
    await tab.route('**/board/goals/notes', route => route.fulfill({json: {notes: [note('n1', 'keep it'), note('n2', 'drop it')]}}));
    await tab.getByRole('link', {name: 'Check them in Goals'}).click();
    await tab.getByRole('heading', {name: 'What you told your leads'}).waitFor();
  }));

test('a task whose address is no web address is named, without a link', () =>
  at('goals', COMPUTER, async tab => {
    const bad = note('n1', 'keep it');
    board.goals = {...board.goals!, noted: [{...bad, task: {...bad.task, url: 'javascript:alert(1)'}}], notedAll: 1};
    await tab.getByText(/^About acme\/storefront\/?#?41, Invoice payment/).first().waitFor();
    assert.equal(await tab.getByRole('link', {name: /storefront.*41/}).count(), 0);
  }));

for (const [name, size] of [['a computer', COMPUTER], ['a phone', PHONE]] as const) {
  test(`a note is seen, said to be wrong, and what is right is told, on ${name}`, () =>
    at('goals', size, async (tab, sent) => {
      board.goals = {...board.goals!, noted: ['one', 'two', 'three', 'four'].map(w => note(`n-${w}`, `words ${w}`)), notedAll: 12};
      await tab.route('**/board/goals', route => (route.request().postDataJSON().do === 'tell' ? (sent.push(route.request().postDataJSON()), route.fulfill({json: {now: '', told: ['coordinator']}})) : route.request().postDataJSON().do === 'strike' ? (sent.push(route.request().postDataJSON()), route.fulfill({json: {now: '', strike: 's1', told: [agent('checkout-lead'), agent('goal-lead')]}})) : route.fallback()));
      await tab.getByText('words three').waitFor();
      assert.equal(await tab.getByText('words four').count(), 0, 'three stand open');
      await tab.getByRole('link', {name: 'All notes (12), 1 more is new'}).waitFor();
      await tab.getByText(/About acme\/storefront#41.*, Invoice payment/).first().waitFor();
      assert.equal(await tab.getByRole('link', {name: /acme\/storefront#41/}).first().getAttribute('href'), 'https://example.test/acme/storefront/41');
      await fits(tab);
      await until(tab, () => sent.length === 1);
      assert.deepEqual(without(sent[0]), {do: 'seen', notes: ['n-one', 'n-two', 'n-three']});
      await tab.getByRole('button', {name: 'That is wrong'}).first().click();
      await tab.getByText('Withdrawn. checkout-lead and goal-lead are told.').waitFor();
      assert.equal(await tab.getByText(/was told/).count(), 0);
      await tab.getByLabel('Tell checkout-lead what is right (if you like)').fill('only for firms');
      await tab.getByRole('button', {name: 'Tell', exact: true}).click();
      await tab.getByText('The coordinator was told.').waitFor();
      await tab.getByRole('button', {name: 'Undo'}).click();
      await until(tab, () => sent.length === 4);
      assert.deepEqual(sent.slice(1).map(without), [{do: 'strike', note: 'n-one'}, {do: 'tell', note: 'n-one', words: 'only for firms'}, {do: 'undo', strike: 's1'}]);
      await fits(tab);
    }));
}

test('a note is seen only after a while with the page before someone’s eyes', () =>
  at('goals', COMPUTER, async (tab, sent) => {
    await tab.evaluate(() => void (document.hasFocus = () => false));
    board.goals = {...board.goals!, noted: [note('n-one', 'keep it')], notedAll: 1};
    await tab.getByText('keep it', {exact: true}).waitFor();
    await tab.waitForTimeout(3000);
    assert.equal(sent.length, 0, 'nobody is there');
    await tab.evaluate(() => {
      document.hasFocus = () => true;
      window.dispatchEvent(new Event('focus'));
    });
    await tab.waitForTimeout(500);
    assert.equal(sent.length, 0, 'not at once');
    await until(tab, () => sent.length === 1);
    assert.deepEqual(without(sent[0]), {do: 'seen', notes: ['n-one']});
  }));

test('all the notes are a page of their own', () =>
  at('goals', COMPUTER, async tab => {
    board.goals = {...board.goals!, noted: [], notedAll: 2};
    await tab.route('**/board/goals/notes', route => route.fulfill({json: {notes: [note('n1', 'keep it'), {...note('n2', 'drop it'), struck: 's2', canUndo: true}]}}));
    await tab.getByRole('link', {name: 'All notes (2)'}).click();
    await tab.getByText('drop it').waitFor();
    await tab.getByText('Withdrawn.', {exact: true}).waitFor();
    await tab.getByRole('button', {name: 'Undo'}).waitFor();
    assert.equal(await tab.getByLabel(/Tell checkout-lead/).count(), 0, 'no field stands open for an old one');
    await tab.getByRole('button', {name: 'Say what is right'}).click();
    await tab.getByLabel(/Tell checkout-lead/).waitFor();
    await fits(tab);
  }));

test('on a phone the title of all the notes stands clear of Start new', () =>
  at('goals', PHONE, async tab => {
    board.goals = {...board.goals!, noted: [], notedAll: 1};
    await tab.route('**/board/goals/notes', route => route.fulfill({json: {notes: [note('n1', 'keep it')]}}));
    await tab.getByRole('link', {name: 'All notes (1)'}).click();
    await tab.getByText('keep it', {exact: true}).waitFor();
    const title = await tab.getByRole('heading', {name: 'What you told your leads'}).boundingBox();
    const start = await tab.getByRole('button', {name: 'Start new'}).boundingBox();
    assert.ok(title && start && title.y >= start.y + start.height, JSON.stringify({title, start}));
  }));

test('a goal’s page has its newest decisions and the way to all of them', () =>
  at(goal, COMPUTER, async tab => {
    await tab.getByText('“Keep paying by invoice, but only for firms.”').waitFor();
    await tab.getByRole('link', {name: 'All 7'}).click();
    await tab.getByRole('heading', {name: 'Decisions', exact: true}).waitFor();
  }));
