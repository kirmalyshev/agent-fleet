// The Kanban tab in a real browser (#1253, brief 2). Invented data.
import assert from 'node:assert/strict';
import {after, before, test} from 'node:test';
import {chromium, type Browser, type Page} from 'playwright';
import {fakeHub} from './fakeHub.ts';
import {fleet} from './kanbanFleet.ts';

let browser: Browser;
before(async () => {
  browser = await chromium.launch();
});
after(() => browser.close());

async function open(run: (page: Page, hub: Awaited<ReturnType<typeof fakeHub>>) => Promise<void>, width = 1440) {
  const hub = await fakeHub(600_000, fleet());
  const context = await browser.newContext({viewport: {width, height: 900}});
  const problems: string[] = [];
  context.on('weberror', error => problems.push(error.error().message));
  try {
    const page = await context.newPage();
    await page.goto(`${hub.url}#tab=kanban&token=good`);
    await page.getByRole('heading', {level: 1, name: 'Kanban'}).waitFor();
    await run(page, hub);
    assert.deepEqual(problems, []);
  } finally {
    await context.close();
    hub.close();
  }
}

const question = (page: Page, text: string) => page.getByRole('button', {name: new RegExp(text)});

for (const [width, across] of [[390, 1], [1440, 3], [2529, 6]]) {
  test(`${across} column(s) at ${width} px, nothing over an edge`, () =>
    open(async page => {
      // A column's title is the button that opens it.
      const titles = page.getByRole('button', {name: /^(Waiting on you|Blocked|In review|Working|Queued|Done, 24 h)/});
      const boxes = await titles.evaluateAll(all => all.map(h => h.getBoundingClientRect().toJSON()));
      assert.equal(boxes.length, 6);
      assert.equal(new Set(boxes.map(b => Math.round(b.x))).size, across);
      assert.ok(await page.evaluate(() => [...document.querySelectorAll('body *')].filter(n => n.getBoundingClientRect().width > 0 && !n.closest('[popover], dialog')).every(n => n.getBoundingClientRect().right <= innerWidth + 1)));
      // Nothing runs out of its card either: names are shortened, questions wrap.
      assert.deepEqual(
        await page.evaluate(() =>
          [...document.querySelectorAll('.astryx-card .astryx-card')].flatMap(card => {
            const edge = card.getBoundingClientRect().right;
            return [...card.querySelectorAll('span, a, button')]
              .filter(n => n.getBoundingClientRect().width > 0 && n.getBoundingClientRect().right > edge + 1 && !n.closest('[popover]'))
              .map(n => n.textContent!.slice(0, 60));
          }),
        ),
        [],
      );
    }, width));
}

test('a lead’s question opens in place and is answered there, with Undo', () =>
  open(async (page, hub) => {
    await question(page, 'Which plan should').click();
    await page.getByRole('button', {name: /Yearly first/}).click();
    await page.getByRole('button', {name: 'Undo'}).click();
    await page.getByRole('button', {name: /Yearly first/}).waitFor();
    assert.equal(hub.posts.length, 1);
    assert.equal(hub.item('first').pending, null);
    assert.equal(await page.getByRole('link', {name: 'Open in the Inbox'}).getAttribute('href'), '#inbox/first');
  }));

test('an answer given on Kanban shows as sent once the board says so', () =>
  open(async (page, hub) => {
    await question(page, 'Which plan should').click();
    await page.getByRole('button', {name: /Yearly first/}).click();
    await page.getByRole('button', {name: 'Undo'}).waitFor();
    hub.change(items => void Object.assign(items[0], {pending: null, answer: {answer: 'Yearly first', acked: null}}));
    await page.getByText('Answered: Yearly first').waitFor();
  }));

test('an implementer’s question has no buttons', () =>
  open(async page => {
    await question(page, 'Rename the column').click();
    await page.getByText('Its lead answers this one.').waitFor();
    assert.equal(await page.getByRole('button', {name: /Keep the name/}).count(), 0);
  }));

test('done and needs-an-owner start closed; a long column shows 50, then all', () =>
  open(async page => {
    assert.equal(await page.getByText('shipped-yesterday').count(), 0);
    await page.getByRole('button', {name: /Done, 24 h/}).click();
    await page.getByText('shipped-yesterday').waitFor();
    assert.equal(await page.getByText('nobody-holds-this').count(), 0);
    assert.equal(await page.getByText(/^queued-/).count(), 50);
    await page.getByRole('button', {name: 'show all 60'}).click();
    assert.equal(await page.getByText(/^queued-/).count(), 60);
  }));
