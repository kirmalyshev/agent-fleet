// A task's own page and the reply under a report (#3251), over the built page with invented data.
import assert from 'node:assert/strict';
import {after, before, test} from 'node:test';
import {chromium, type Browser, type Page} from 'playwright';
import type {Board} from '../src/board.ts';
import {appFile, boardPage} from './appFiles.ts';
import {fontAt} from './fontFiles.ts';
import {BARE, CARD, LEAD, LINKED, REPORT, WRITER, board, linkedTalk, reportTalk, taskTalk} from './sayFixture.ts';

let browser: Browser;
before(async () => void (browser = await chromium.launch()));
after(() => browser.close());

type Sent = {press: string; text: string; task?: string; given?: string};
type Answer = {status?: number; json: unknown};
const SIZES = {wide: {width: 1280, height: 860}, phone: {width: 390, height: 844}};

async function open(hash: string, run: (page: Page, sent: Sent[]) => Promise<void>, {size = 'wide', scheme = 'dark', data = board(), answer = () => ({json: {to: {agent: WRITER, as: 'owner'}, duplicate: false}})}: {size?: keyof typeof SIZES; scheme?: 'dark' | 'light'; data?: Board; answer?: (nth: number) => Answer} = {}) {
  const isPhone = size === 'phone';
  const context = await browser.newContext({viewport: SIZES[size], colorScheme: scheme, hasTouch: isPhone, isMobile: isPhone});
  const sent: Sent[] = [];
  const problems: string[] = [];
  try {
    const page = await context.newPage();
    page.setDefaultTimeout(10_000);
    page.on('pageerror', e => problems.push(e.message));
    await page.route('**/*', route => {
      const {pathname, searchParams} = new URL(route.request().url());
      if (pathname === '/') return route.fulfill({contentType: 'text/html; charset=utf-8', body: boardPage()});
      const script = appFile(pathname);
      if (script !== undefined) return route.fulfill({contentType: 'text/javascript', body: script});
      const font = fontAt(pathname);
      if (font) return route.fulfill({contentType: 'font/woff2', body: font});
      if (pathname === '/board') return route.fulfill({json: data});
      if (pathname === '/board/panes') return route.fulfill({json: {panes: []}});
      if (pathname === '/board/say' && route.request().method() === 'POST') {
        sent.push(route.request().postDataJSON() as Sent);
        return route.fulfill(answer(sent.length));
      }
      if (pathname === '/board/say') {
        const task = searchParams.get('task');
        return route.fulfill({json: task === LINKED ? linkedTalk() : task ? taskTalk() : reportTalk()});
      }
      return route.fulfill({status: 404});
    });
    await page.goto('http://hub.invalid/#tab=inbox&token=good');
    await page.getByText('Sent to the coordinator').first().waitFor();
    await page.goto(`http://hub.invalid/${hash}`);
    await run(page, sent);
    assert.deepEqual(problems, []);
  } finally {
    await context.close();
  }
}

const field = (page: Page) => page.getByRole('textbox', {name: 'A question, a change, or what to do next'});
const send = (page: Page) => page.locator('[data-say]').getByRole('button', {name: 'Send'});
const at = (id: string) => `#tasks/task=${encodeURIComponent(id)}`;

for (const [tab, name] of [['tasks', 'Import the old recipe cards'], ['kanban', 'recipes/import-old-cards']] as const) {
  test(`a task with no web address opens from ${tab}`, () =>
    open(`#${tab}`, async page => {
      await page.getByRole('link', {name}).first().click();
      await page.getByRole('heading', {name: 'Import the old recipe cards'}).waitFor();
      assert.equal(new URL(page.url()).hash, at(BARE));
      await page.getByText('After the search. Defer it, we will come back later').waitFor();
      await page.getByText('recipes-lead:').waitFor();
      await page.locator('[data-said=read]').getByText('Please go on with the import').waitFor();
    }));
}

test('a web address stands by the title, and the page tells of a task that is gone', () =>
  open(at(LINKED), async page => {
    const out = page.getByRole('link', {name: /Open acme\/shop#7/});
    assert.equal(await out.getAttribute('href'), 'https://github.com/acme/shop/issues/7');
    const [link, state] = [await out.boundingBox(), await page.getByText('State', {exact: true}).boundingBox()];
    assert.ok(link!.y < state!.y);
    await page.goto(`http://hub.invalid/${at('task:none')}`);
    await page.getByText('This task is not on the board any more.').waitFor();
  }));

for (const size of ['wide', 'phone'] as const) {
  test(`a waiting task says the same on its page as in the list (${size})`, () => {
    const data = board();
    const wait = {kind: 'outside', who: 'Acme support', what: 'The key for the old cards', timed: true, idle: false} as const;
    data.waits = {[BARE]: {...wait, holds: true}, [LINKED]: {...wait, holds: false}};
    data.state.blockers = {b1: {task: BARE, what: wait.what}};
    const words = 'Waits for Acme support, outside the fleet · no next look set';
    return open('#tasks', async page => {
      await page.getByText(words, {exact: true}).first().waitFor();
      for (const [id, state] of [[BARE, 'waits'], [LINKED, 'working']] as const) {
        await page.goto(`http://hub.invalid/${at(id)}`);
        const task = page.locator(`[data-task="${id}"]`);
        await task.getByText(words, {exact: true}).waitFor();
        // The owner's own state stands after its name, so the task's is the first.
        assert.equal(await task.getByText(/^(waits|working)$/).first().innerText(), state);
        assert.equal(await task.getByText(/Waits for/).count(), 1);
        assert.equal(await task.getByText(wait.what, {exact: true}).count(), id === BARE ? 1 : 0);
      }
    }, {data, size});
  });
}

for (const [size, scheme] of [['wide', 'dark'], ['phone', 'light']] as const) {
  test(`words on a task are sent once and the page says who got them (${size}, ${scheme})`, () =>
    open(at(BARE), async (page, sent) => {
      await page.getByText('Goes to recipes-import-implementer, who has this task.').waitFor();
      assert.ok(await send(page).isDisabled());
      await field(page).fill('Start with the cakes');
      await send(page).click();
      await page.getByText('Sent to recipes-lead, as recipes-import-implementer no longer has it or is not up.').waitFor();
      assert.equal(await field(page).inputValue(), '');
      assert.equal(sent.length, 1);
      assert.deepEqual({...sent[0], press: ''}, {task: BARE, press: '', text: 'Start with the cakes'});
      assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'nothing runs out at the side');
    }, {size, scheme, answer: () => ({json: {to: {agent: LEAD, as: 'lead'}, duplicate: false}})}));
}

test('a refused message keeps its words, and Send again is the same press', () =>
  open(at(BARE), async (page, sent) => {
    await field(page).fill('Start with the cakes');
    await send(page).click();
    await page.getByText('Not sent: nobody is up').waitFor();
    assert.equal(await field(page).inputValue(), 'Start with the cakes');
    await send(page).click();
    await page.getByText('Sent to recipes-import-implementer.').waitFor();
    assert.equal(sent[0]!.press, sent[1]!.press);
  }, {answer: nth => (nth === 1 ? {status: 409, json: {error: 'nobody is up'}} : {json: {to: {agent: WRITER, as: 'owner'}, duplicate: false}})}));

test('a report shows the answer of its card and takes a reply', () =>
  open('#inbox', async (page, sent) => {
    await page.locator(`[data-report-card="${CARD}"]`).getByText('You answered').waitFor();
    await page.getByRole('button', {name: 'Reply'}).click();
    await page.getByText('Goes to the coordinator. The answer comes as a report in the Inbox.').waitFor();
    await page.getByRole('textbox', {name: 'Reply to this report'}).fill('Start the import');
    await send(page).click();
    await page.getByText('Sent to the coordinator.').waitFor();
    assert.deepEqual({...sent[0], press: ''}, {given: REPORT, press: '', text: 'Start the import'});
  }, {answer: () => ({json: {to: {agent: 'agent:studio/acme/coordinator', as: 'coordinator'}, duplicate: false}})}));

test('on a phone the press that closes a report comes after the reply', () =>
  open('#inbox', async page => {
    await page.getByRole('button', {name: 'Whole report'}).click();
    const [reply, close] = [await page.getByRole('button', {name: 'Reply'}).boundingBox(), await page.getByRole('button', {name: 'Close the report'}).boundingBox()];
    assert.ok(reply!.y < close!.y);
  }, {size: 'phone'}));

test('a card that still waits is a link from the report', () => {
  const data = board();
  data.given!.sent[0]!.card = {id: CARD, question: 'Now or later?', open: true};
  return open('#inbox', async page => {
    assert.equal(await page.getByRole('link', {name: 'Now or later?'}).getAttribute('href'), `#inbox/${CARD}`);
  }, {data});
});

test('with a hub that has no such way the page offers no field', () => {
  const data = board();
  delete data.given!.says;
  delete data.given!.sent[0]!.card;
  return open('#inbox', async page => {
    assert.equal(await page.getByRole('button', {name: 'Reply'}).count(), 0);
    await page.goto(`http://hub.invalid/${at(BARE)}`);
    await page.getByRole('heading', {name: 'Import the old recipe cards'}).waitFor();
    assert.equal(await page.locator('[data-say]').count(), 0);
  }, {data});
});

test('a task opened far down the list starts at its top', () => {
  const data = board();
  for (let i = 0; i < 60; i++) data.state.tasks![`task:recipes/more-${i}`] = {phase: {kind: 'queued'}, since: new Date(Date.now() - 9e7 - i * 1e6).toISOString(), title: `Recipe number ${i}`, url: null} as never;
  return open('#tasks', async page => {
    const last = page.getByRole('link', {name: 'Recipe number 40'});
    for (let i = 0; i < 20 && !(await last.count()); i++) { await page.mouse.move(700, 500); await page.mouse.wheel(0, 3000); await page.waitForTimeout(100); }
    await last.click();
    const title = page.getByRole('heading', {name: 'Recipe number 40'});
    await title.waitFor();
    const box = await title.boundingBox();
    assert.ok(box!.y > 0 && box!.y < 400, `the title stands at ${box!.y}`);
  }, {data});
});
