// The panes' parts in the Inbox and the Kanban (#1465 step 4). Invented content.
import assert from 'node:assert/strict';
import {test} from 'node:test';
import type {Page, WebSocketRoute} from 'playwright';
import type {Board} from '../src/board.ts';
import {fakeHub} from './harness.ts';

const at = (role: string) => `agent:studio/acme/${role}`;
const coordinator = at('coordinator');
const lead = at('pay-lead');
const far = at('far-lead');
const builder = at('export-builder');
const seat = (agent: string, reason: string | null = null) => ({agent, role: agent === coordinator ? 'root-coordinator' : 'domain-lead', domain: null, host: 'studio', life: 'a', state: 'idle', reason});
const PANES = {panes: [seat(coordinator), seat(lead), seat(far, 'it is on another machine')]};

const since = '2026-01-01T00:00:00Z';
const ask = (id: string, by: string, question: string) => ({id, ask: {by, question, since, options: ['Yes', 'No']}});
const ASKS = [ask('q1', coordinator, 'Ship the cart?'), ask('q2', lead, 'Keep the export?'), {...ask('q3', builder, 'Which format?'), lead: {agent: lead, title: 'Payments'}}, ask('q4', far, 'Move the import?')];
const owned = (owner: string, title: string) => ({phase: {kind: 'owned', owner, sub: 'working'}, since, title});
const BOARD = {
  state: {
    agents: {[coordinator]: {state: 'working', host: 'studio', since}, [lead]: {state: 'blocked', host: 'studio', since}, [far]: {state: 'done', host: 'mini', since}, [builder]: {state: 'idle', host: 'studio', since}},
    tasks: {'task:acme/shop#1': owned(lead, 'Cart totals'), 'task:acme/shop#2': owned(builder, 'Export per month')},
    // What the Kanban draws its question cards from.
    asks: {q1: ASKS[0].ask, q3: ASKS[2].ask},
    worktrees: {},
    resources: {},
    mail: {},
    hosts: {},
  },
  findings: [],
  inbox: ASKS,
} as unknown as Board;

let inbox = BOARD.inbox;
let panes = PANES;
const hub = fakeHub(path => (path === '/board' ? {...BOARD, inbox} : path === '/board/panes' ? panes : undefined));

const DESK = {viewport: {width: 1440, height: 900}};
const PHONE = {viewport: {width: 390, height: 844}, hasTouch: true, isMobile: true};
const hash = (page: Page) => page.evaluate(() => decodeURIComponent(location.hash));
const card = (page: Page, id: string) => page.locator(`[data-card="${id}"]`);
const open = (page: Page) => page.getByRole('link', {name: 'Open pane'});
/** On a card each name is the way to its pane (#2881). */
const names = (page: Page, id?: string) => page.locator(`${id ? `[data-card="${id}"]` : '[data-card]'} a[href^="#panes/"]`);
// Each from the same Inbox, whatever the one before it left.
const run = (name: string, at: string, size: typeof DESK | typeof PHONE, body: (page: Page) => Promise<void>) =>
  test(name, () => {
    inbox = BOARD.inbox;
    return hub.open(`#tab=${at}&token=good`, size, body);
  });
const sockets = (page: Page) =>
  page.routeWebSocket(/\/board\/pane\?/, (route: WebSocketRoute) => {
    for (const type of ['answers', 'composes']) route.send(JSON.stringify({type}));
  });

run('a question of an agent with a pane opens it, by name and by Alt+O', 'inbox', DESK, async page => {
  await sockets(page);
  await names(page, 'q1').first().waitFor();
  assert.equal(await open(page).count(), 0);
  assert.equal(await names(page, 'q4').count(), 0, 'not for one with no seat or no terminal');
  // One an implementer asked opens the pane of the lead it names.
  await card(page, 'q3').focus();
  await page.keyboard.press('Alt+o');
  assert.equal(await hash(page), `#panes/${lead}`);
  await page.goBack();
  await names(page, 'q3').first().waitFor();
  for (const id of ['q4']) {
    await card(page, id).focus();
    await page.keyboard.press('Alt+o');
    assert.ok(!(await hash(page)).startsWith('#panes'));
  }
  await card(page, 'q2').focus();
  await page.keyboard.press('Alt+o');
  assert.equal(await hash(page), `#panes/${lead}`);
  await page.goBack();
  await names(page, 'q1').first().click();
  assert.equal(await hash(page), '#panes/coordinator');
});

run('the card inside Panes has no such button', 'inbox', DESK, async page => {
  await sockets(page);
  await page.evaluate(() => void (location.hash = 'panes/coordinator'));
  await page.getByRole('button', {name: 'Answer', exact: true}).click();
  await card(page, 'q1').waitFor();
  assert.equal(await open(page).count(), 0);
});

run('a phone’s question screen opens the pane by the name', 'inbox', PHONE, async page => {
  await page.evaluate(() => void (location.hash = 'inbox/q2'));
  await page.locator(`a[href="#panes/${encodeURIComponent(lead)}"]`).first().tap();
  assert.equal(await hash(page), `#panes/${lead}`);
});

for (const [size, width] of [[DESK, 1440], [PHONE, 390]] as const) {
  run(`the Kanban links a card’s agent to its pane, at ${width}`, 'inbox', size, async page => {
    await page.evaluate(() => void (location.hash = 'kanban'));
    await page.getByText('Cart totals').waitFor();
    const row = (text: string) => page.locator('[data-row]').filter({hasText: text});
    await row('Cart totals').getByRole('link', {name: 'Open pane'}).waitFor();
    assert.equal(await row('Export per month').getByRole('link', {name: 'Open pane'}).count(), 0);
    assert.equal(await row('Which format?').getByRole('link', {name: 'Open pane'}).getAttribute('href'), `#panes/${encodeURIComponent(lead)}`);
    await row('Ship the cart?').getByRole('link', {name: 'Open pane'}).click();
    assert.equal(await hash(page), '#panes/coordinator');
  });
}

run('the Inbox asks for the seats rarely, and not at all with nothing to ask about', 'inbox', DESK, async page => {
  let asked = 0;
  page.on('request', request => void (request.url().endsWith('/board/panes') && asked++));
  await names(page, 'q1').first().waitFor();
  asked = 0;
  for (let i = 0; i < 5; i++) {
    await page.clock.runFor(3000);
    await page.waitForTimeout(100);
  }
  assert.equal(asked, 0);
  inbox = [];
  await page.reload();
  await page.waitForFunction(() => document.title.startsWith('Inbox') && !document.querySelector('[data-card]'));
  asked = 0;
  await page.clock.runFor(40_000);
  await page.waitForTimeout(200);
  inbox = BOARD.inbox;
  assert.equal(asked, 0);
});

run('an Inbox card shows its asker’s state by the panes’ mark', 'inbox', DESK, async page => {
  await card(page, 'q1').locator('[data-mark="working"]').waitFor();
  assert.equal(await card(page, 'q2').locator('[data-mark="asking"]').getAttribute('aria-label'), 'blocked');
  // The mark is of the agent the card names: q3's is its lead.
  await card(page, 'q3').locator('[data-mark="asking"]').waitFor();
  await card(page, 'q4').locator('[data-mark="done"]').waitFor();
});

run('the Agents table draws the same marks', 'inbox', DESK, async page => {
  await page.evaluate(() => void (location.hash = 'agents'));
  for (const [agent, shape] of [['coordinator', 'working'], ['pay-lead', 'asking'], ['export-builder', 'idle'], ['far-lead', 'done']]) {
    await page.getByRole('row').filter({hasText: agent}).first().locator(`[data-mark="${shape}"]`).waitFor();
  }
});

run('a phone’s Inbox list and question screen use them too', 'inbox', PHONE, async page => {
  await page.getByText('Ship the cart?').waitFor();
  assert.ok((await page.locator('[data-mark="asking"]').count()) >= 4);
  await page.locator('[data-mark="working"]').waitFor();
  await page.evaluate(() => void (location.hash = 'inbox/q3'));
  await card(page, 'q3').locator('[data-mark="asking"]').waitFor();
});

const icon = (page: Page) => page.evaluate(() => document.querySelector<HTMLLinkElement>('link[rel="icon"]')!.getAttribute('href')!);

for (const [size, width] of [[DESK, 1440], [PHONE, 390]] as const) {
  run(`the title says how many wait and the icon carries a mark, at ${width}`, 'inbox', size, async page => {
    await page.waitForFunction(() => document.title === '(4) Inbox · agent-fleet board');
    const marked = await icon(page);
    inbox = [];
    await page.clock.runFor(4000);
    await page.waitForFunction(() => document.title === 'Inbox · agent-fleet board');
    inbox = BOARD.inbox;
    const plain = await icon(page);
    assert.notEqual(marked, plain);
    assert.ok(marked.startsWith(plain.replace('%3C/svg%3E', '')), 'the same icon, with more on it');
  });
}

const box = async (locator: ReturnType<Page['locator']>) => (await locator.boundingBox())!;
const middle = (b: {y: number; height: number}) => b.y + b.height / 2;
/** On the row of `text`, or under it with its words starting where the text does. */
const onTheRow = async (link: ReturnType<Page['locator']>, text: ReturnType<Page['locator']>) => assert.ok(Math.abs(middle(await box(link)) - middle(await box(text))) <= 4, 'on one row');
/** Where the words of an element start, whatever padding its box has. */
const wordsAt = (locator: ReturnType<Page['locator']>) =>
  locator.evaluate(node => {
    const words = document.createTreeWalker(node, NodeFilter.SHOW_TEXT).nextNode()!;
    const range = document.createRange();
    range.selectNodeContents(words);
    return range.getBoundingClientRect().x;
  });
const linedUp = async (link: ReturnType<Page['locator']>, text: ReturnType<Page['locator']>) => assert.ok(Math.abs((await wordsAt(link)) - (await wordsAt(text))) <= 1, `${await wordsAt(link)} under ${await wordsAt(text)}`);

run('Open pane stands on the asker’s row, or lined up with the card’s text', 'inbox', DESK, async page => {
  await page.evaluate(() => void (location.hash = 'kanban'));
  const row = (text: string) => page.locator('[data-row]').filter({hasText: text});
  await onTheRow(row('Cart totals').getByRole('link', {name: 'Open pane'}), row('Cart totals').getByText('· studio'));
  await linedUp(row('Ship the cart?').getByRole('link', {name: 'Open pane'}), row('Ship the cart?').getByText('Ship the cart?'));
});

run('on a phone it is lined up with the text and high enough for a finger', 'inbox', PHONE, async page => {
  await page.evaluate(() => void (location.hash = 'inbox/q2'));
  await names(page, 'q2').first().waitFor();
  assert.ok((await box(names(page, 'q2').first())).height >= 44);
  await page.evaluate(() => void (location.hash = 'kanban'));
  const link = page.locator('[data-row]').filter({hasText: 'Cart totals'}).getByRole('link', {name: 'Open pane'});
  await link.waitFor();
  assert.ok((await box(link)).height >= 44);
});
