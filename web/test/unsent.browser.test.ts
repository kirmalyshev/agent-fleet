// `web/unsent.js`, the phone app's question before it changes hubs (#2724), against the real board.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {test} from 'node:test';
import type {Page} from 'playwright';
import {engine} from './engine.ts';
import {fakeHub as fakeHub_, inbox} from './fakeHub.ts';
import {change, CHECKOUT, closing, goalPage, withGoals} from './goalsFixture.ts';
import {fakeHub} from './harness.ts';

const SCRIPT = readFileSync(new URL('../unsent.js', import.meta.url), 'utf8');
const PHONE = {viewport: {width: 390, height: 844}, hasTouch: true, isMobile: true};

const seat = {agent: 'agent:studio/acme/coordinator', role: 'root-coordinator', domain: null, host: 'studio', life: 'a', state: 'idle', reason: null};
const board = {...withGoals(), inbox: inbox(), pane_message_field: true};
const hub = fakeHub(path => (path === '/board' ? board : path === '/board/panes' ? {panes: [seat]} : path === '/board/goals/goal' ? {...goalPage(), change: change(), closing: closing()} : undefined));

const unsent = (page: Page) => page.evaluate(SCRIPT);
const open = (hash: string, run: (page: Page) => Promise<void>) =>
  hub.open('#tab=inbox&token=good', PHONE, async page => {
    await page.getByText('Which plan should the pricing page show first?').first().waitFor();
    assert.equal(await unsent(page), false, 'a board nobody typed on');
    if (hash) await page.evaluate(to => void (location.hash = to), hash);
    await run(page);
  });

test('the words of Start new are unsent, also after its window closes', () =>
  open('', async page => {
    await page.getByRole('button', {name: 'Start new'}).click();
    await page.getByRole('textbox', {name: 'What should the fleet do?'}).fill('A made-up task');
    assert.equal(await unsent(page), true);
    await page.keyboard.press('Escape');
    await page.getByRole('textbox', {name: 'What should the fleet do?'}).waitFor({state: 'detached'});
    assert.equal(await unsent(page), true, 'held in storage');
  }));

/** The Inbox of a hub that takes presses, on the question `id`. */
async function onQuestion(id: string, run: (page: Page) => Promise<void>) {
  const taking = await fakeHub_(600_000);
  const browser = await engine.launch();
  try {
    const page = await (await browser.newContext(PHONE)).newPage();
    await page.goto(`${taking.url}#token=good`);
    await page.locator(`a[href="#inbox/${id}"]`).click();
    await page.locator('[data-question]').waitFor();
    // No answer is taken in the half second after the screen opened.
    await page.waitForTimeout(700);
    assert.equal(await unsent(page), false, 'a question nobody touched');
    await run(page);
  } finally {
    await browser.close();
    taking.close();
  }
}
const screen = (page: Page) => page.locator('[data-question]');
/** To another tab: the question's field is gone, and only storage holds its words. */
const leave = async (page: Page) => {
  await page.evaluate(() => void (location.hash = 'agents'));
  await screen(page).waitFor({state: 'detached'});
};

test('an answer being written is unsent, also after leaving', () =>
  onQuestion('third', async page => {
    await screen(page).getByRole('textbox').fill('publish on Tuesday');
    await leave(page);
    assert.equal(await unsent(page), true);
  }));

test('an attached file is unsent', () =>
  onQuestion('third', async page => {
    // Never answered: the upload stays on its way.
    await page.route(/\/files\?name=/, () => {});
    await screen(page).locator('input[type=file]').setInputFiles({name: 'a.txt', mimeType: 'text/plain', buffer: Buffer.from('a')});
    await leave(page);
    assert.equal(await unsent(page), true);
  }));

test('an option that waits for its note is unsent', () =>
  onQuestion('first', async page => {
    await screen(page).getByRole('button', {name: /^Something else/}).click();
    await screen(page).getByLabel('What should change?').waitFor();
    await leave(page);
    assert.equal(await unsent(page), true);
  }));

test('a press the hub never confirms is unsent', () =>
  onQuestion('third', async page => {
    await page.route('**/board/answer', () => {});
    await screen(page).getByRole('button', {name: /^Publish/}).click();
    await leave(page);
    assert.equal(await unsent(page), true);
  }));

test("a pane's message is unsent while shown and after leaving; a sent one is not", () =>
  hub.open('#tab=kanban&token=good', PHONE, async page => {
    await page.routeWebSocket(/\/board\/pane\?/, socket => {
      socket.onMessage(said => {
        const {n} = JSON.parse(String(said)) as {n?: number};
        if (n) socket.send(JSON.stringify({type: 'typed', n}));
      });
      for (const type of ['answers', 'composes']) socket.send(JSON.stringify({type}));
      socket.send(JSON.stringify({type: 'terminal.frame', width: 120, height: 30, bytes: Buffer.from('live screen').toString('base64')}));
    });
    // The route reaches only a page loaded after it.
    await page.reload();
    const field = page.getByRole('textbox', {name: 'Message to the agent'});
    const toPane = async () => {
      await page.evaluate(() => void (location.hash = 'panes/coordinator'));
      await field.waitFor();
    };
    await toPane();
    await field.fill('look at the failing test');
    assert.equal(await unsent(page), true);
    await page.evaluate(() => void (location.hash = 'kanban'));
    await field.waitFor({state: 'detached'});
    assert.equal(await unsent(page), true, 'held in storage');
    await toPane();
    await page.getByRole('button', {name: 'Send', exact: true}).click();
    await page.waitForFunction(() => !document.querySelector<HTMLTextAreaElement>('[data-composer] textarea')?.value);
    assert.equal(await unsent(page), false, 'what was sent is kept for recall, and is not unsent');
  }));

test('a filter is no unsent word', () =>
  open('agents', async page => {
    await page.getByRole('textbox', {name: 'Filter'}).fill('cart');
    assert.equal(await unsent(page), false);
  }));

for (const [press, field] of [['No, keep it…', 'Why not?'], ['Not yet…', 'What is missing?']] as const)
  test(`the words of "${field}" are unsent, also behind Back`, () =>
    open(`goals/${CHECKOUT}`, async page => {
      await page.getByRole('button', {name: press}).click();
      await page.getByLabel(field).fill('Both stores.');
      assert.equal(await unsent(page), true);
      await page.getByRole('button', {name: 'Back', exact: true}).click();
      await page.getByLabel(field).waitFor({state: 'detached'});
      assert.equal(await unsent(page), true);
    }));

test('the words of a reword are unsent, also after its window closes', () =>
  open(`goals/${CHECKOUT}`, async page => {
    await page.getByRole('button', {name: 'Change', exact: true}).click();
    await page.getByRole('menuitem', {name: 'Reword'}).click();
    // Emptied, with other words changed: no draft text, and still words the hub does not have.
    await page.getByLabel('How we will know it').fill('At once.');
    await page.getByLabel('What should be true in the end').fill('');
    await page.keyboard.press('Escape');
    await page.getByRole('dialog').waitFor({state: 'detached'});
    assert.equal(await unsent(page), true);
  }));

test('what is right, typed under a withdrawn note, is unsent, also after leaving', () => {
  const note = {id: 'n-one', words: 'words one', project: 'storefront', by: 'agent:studio/acme/checkout-lead', said: 'chat' as const, at: new Date().toISOString(), struck: 's1', canUndo: false};
  const was = board.goals;
  board.goals = {...was!, noted: [note], notedAll: 1};
  return open('goals', async page => {
    await page.getByRole('button', {name: 'Say what is right'}).click();
    await page.getByLabel('Tell checkout-lead what is right (if you like)').fill('Only for firms.');
    await page.evaluate(() => void (location.hash = 'agents'));
    await page.getByLabel('Tell checkout-lead what is right (if you like)').waitFor({state: 'detached'});
    assert.equal(await unsent(page), true);
  }).finally(() => (board.goals = was));
});

test('a page that is no board cannot say', () =>
  open('', async page => {
    await page.evaluate(() => localStorage.setItem('agent-fleet-inbox-cards', '{'));
    assert.equal(await unsent(page), null);
  }));
