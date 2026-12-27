// The Kanban tab in a real browser (#1253, brief 2). Invented data.
import assert from 'node:assert/strict';
import {availableParallelism} from 'node:os';
import {after, before, suite, test} from 'node:test';
import {chromium, type Browser, type Page} from 'playwright';
import {polled, soon} from './clock.ts';
import {arrived, fakeHub} from './fakeHub.ts';
import {fleet} from './kanbanFleet.ts';

let browser: Browser;
before(async () => {
  browser = await chromium.launch();
});
after(() => browser.close());

async function open(run: (page: Page, hub: Awaited<ReturnType<typeof fakeHub>>) => Promise<void>, width = 1440, state: object = fleet()) {
  const hub = await fakeHub(600_000, state);
  const context = await browser.newContext({viewport: {width, height: 900}});
  const problems: string[] = [];
  context.on('weberror', error => problems.push(error.error().message));
  try {
    const page = await context.newPage();
    await page.clock.install();
    await page.goto(`${hub.url}#tab=kanban&token=good`);
    await page.getByRole('heading', {level: 1, name: 'Kanban'}).waitFor();
    // The heading is there while the tab's file still comes (#2090): a column's title is not.
    await page.getByRole('button', {name: /^Working/}).first().waitFor();
    await run(page, hub);
    assert.deepEqual(problems, []);
  } finally {
    await context.close();
    hub.close();
  }
}

const question = (page: Page, text: string) => page.getByRole('button', {name: new RegExp(text)});

// Side by side: each test has its own hub and browser context.
suite('the Kanban tab', {concurrency: availableParallelism()}, () => {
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
      await soon(page, page.getByText('Answered: Yearly first').waitFor());
    }));

  test('an implementer’s question says so on its closed card, comes last, is not counted, and has no buttons', () =>
    open(async page => {
      // Three questions for the person and the implementer's one.
      const column = page.getByRole('button', {name: /^Waiting on you/});
      assert.match((await column.innerText()).replace(/\s+/g, ' '), /Waiting on you 3$/);
      const low = question(page, 'Rename the column');
      await low.getByText('Its lead answers this one.').waitFor();
      const tops = await Promise.all(['Which plan', 'Delete the', 'Publish the', 'Rename the'].map(async q => (await question(page, q).boundingBox())!.y));
      assert.deepEqual(tops, [...tops].sort((a, b) => a - b));
      await low.click();
      assert.equal(await page.getByRole('button', {name: /Keep the name/}).count(), 0);
    }));

  test('a question a card passes on is not shown, nor counted on the tab; with the card withdrawn it is its lead’s again', () => {
    const state = {...fleet(), passed: {low: 'second'} as Record<string, string>};
    return open(async (page, hub) => {
      const tab = page.getByRole('link', {name: /^Kanban/});
      const count = async () => Number((await tab.innerText()).match(/\d+/)![0]);
      await question(page, 'Delete the').waitFor();
      assert.equal(await question(page, 'Rename the column').count(), 0);
      const before = await count();
      // Withdrawn unanswered: the hub drops the card and its mark.
      delete state.passed.low;
      delete (state.asks as Record<string, unknown>).second;
      hub.change(items => items.filter(i => i.id !== 'second'));
      await soon(page, question(page, 'Rename the column').getByText('Its lead answers this one.').waitFor());
      assert.equal(await question(page, 'Delete the').count(), 0);
      // The card out, the question it passed on in: as many as before.
      assert.equal(await count(), before);
      assert.match((await page.getByRole('button', {name: /^Waiting on you/}).innerText()).replace(/\s+/g, ' '), /Waiting on you 2$/);
    }, 1440, state);
  });

  test('done and needs-an-owner start closed; a long column shows 50, then all', () =>
    open(async page => {
      assert.equal(await page.getByText('shipped-yesterday').count(), 0);
      await page.getByRole('button', {name: /Done, 24 h/}).click();
      await page.getByText('shipped-yesterday').waitFor();
      assert.equal(await page.getByText('nobody-holds-this').count(), 0);
      // A long column is drawn in steps (#1534): 6 cards, then the rest after each paint.
      const queued = page.getByText(/^queued-/);
      await queued.nth(49).waitFor();
      assert.equal(await queued.count(), 50);
      await page.getByRole('button', {name: 'show all 60'}).click();
      await queued.nth(59).waitFor();
      assert.equal(await queued.count(), 60);
    }));

  test('a question with pictures says how many, above the options, with the way to them', () =>
    open(async page => {
      await question(page, 'Which plan should').click();
      const link = page.getByRole('link', {name: 'open it in the Inbox'});
      assert.equal(await link.getAttribute('href'), '#inbox/first');
      const line = (await page.getByText(/^1 picture,/).boundingBox())!;
      assert.ok(line.y < (await page.getByRole('button', {name: /Yearly first/}).boundingBox())!.y);
    }));

  test('an Undo that came too late says so on the card', () =>
    open(async (page, hub) => {
      await question(page, 'Which plan should').click();
      await page.getByRole('button', {name: /Yearly first/}).click();
      await page.route('**/board/undo', route => {
        // Sent as the press was on its way.
        hub.send('first');
        return route.fulfill({status: 409, json: {error: 'Already sent.', answer: 'Yearly first'}});
      });
      await page.getByRole('button', {name: 'Undo'}).click();
      await page.getByText(/^Undo came too late/).waitFor();
    }));

  test('canceled is a neutral word, failed a red one', () =>
    open(async page => {
      await page.getByRole('button', {name: /Done, 24 h/}).click();
      const color = (word: string) => page.getByText(word, {exact: true}).evaluate(n => getComputedStyle(n.closest('.astryx-token')!).backgroundColor);
      assert.notEqual(await color('canceled'), await color('failed'));
    }));

  test('the second click of a double one does not answer the next open question', () =>
    open(async (page, hub) => {
      await question(page, 'Which plan should').click();
      await question(page, 'Delete the').click();
      const next = page.getByRole('button', {name: /Keep them/});
      await next.waitFor();
      // Both clicks at one instant of the page's clock, however slow the machine is: the page
      // refuses an answer only for half a second.
      await page.clock.pauseAt((await page.evaluate(() => Date.now())) + 1000);
      await page.getByRole('button', {name: /Yearly first/}).click();
      await next.click();
      await polled(page);
      await arrived(hub.posts, 1);
      assert.equal(hub.posts.length, 1);
    }));

  test('a question with no options says where to answer it', () =>
    open(async (page, hub) => {
      hub.change(items => void delete items[2].ask.options);
      await question(page, 'Publish the').click();
      await soon(page, page.getByText('No options: write your answer in the Inbox.').waitFor());
    }));

  test('after a press both yellow numbers leave the question out, and Undo brings it back', () =>
    open(async page => {
      const column = async () => (await page.getByRole('button', {name: /^Waiting on you/}).innerText()).replace(/\s+/g, ' ');
      const inbox = page.getByRole('link', {name: /^Inbox/});
      await question(page, 'Which plan should').click();
      await page.getByRole('button', {name: /Yearly first/}).click();
      await page.getByRole('button', {name: 'Undo'}).waitFor();
      // The card names its question already: the line under it does not say it again.
      assert.equal(await page.getByText('Which plan should the pricing page show first?').count(), 1);
      await page.getByText(/^You chose “Yearly first/).waitFor();
      assert.match(await column(), /Waiting on you 2$/);
      assert.match((await inbox.innerText()).replace(/\s+/g, ' '), /Inbox 2$/);
      await page.getByRole('button', {name: 'Undo'}).click();
      await page.getByRole('button', {name: /Yearly first/}).waitFor();
      assert.match(await column(), /Waiting on you 3$/);
    }));
});
