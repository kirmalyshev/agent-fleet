// The page asks for what changed, and every 10 minutes whether its board is still the hub's (#3117).
import assert from 'node:assert/strict';
import {after, before, test} from 'node:test';
import {chromium, type Browser, type Page} from 'playwright';
import {polled, soon} from './clock.ts';
import {arrived, fakeHub} from './fakeHub.ts';

let browser: Browser;
before(async () => {
  browser = await chromium.launch();
});
after(() => browser.close());

type Hub = Awaited<ReturnType<typeof fakeHub>>;
const TEN_MINUTES = 600_000;
const card = (page: Page, id: string) => page.locator(`[data-card="${id}"]`);
const ask = (hub: Hub, id: string, question: string) =>
  hub.change(items => items.map(item => (item.id === id ? {...item, ask: {...item.ask, question}} : item)));

async function open(run: (page: Page, hub: Hub) => Promise<void>, {keeps = false} = {}) {
  const hub = await fakeHub(10_000, {}, {keeps});
  const context = await browser.newContext({viewport: {width: 1440, height: 900}});
  const problems: string[] = [];
  context.on('weberror', error => problems.push(error.error().message));
  try {
    const page = await context.newPage();
    await page.clock.install();
    await page.goto(`${hub.url}#tab=inbox&token=good`);
    await card(page, 'first').waitFor();
    await run(page, hub);
    assert.deepEqual(problems, []);
  } finally {
    await context.close();
    hub.close();
  }
}

/** A change of `second` on the page, by a delta or by a whole board. */
async function sees(page: Page, hub: Hub, question: string) {
  ask(hub, 'second', question);
  await soon(page, card(page, 'second').getByText(question).first().waitFor());
}

/** The first request after 10 minutes, answered. */
async function check(page: Page, hub: Hub) {
  const from = hub.asked.length;
  await page.clock.fastForward(TEN_MINUTES);
  while (!hub.asked.slice(from).includes('?whole=1')) await polled(page);
  await polled(page);
}

test('the first request says that it will ask for changes, and the next ones get only those', () =>
  open(async (page, hub) => {
    assert.equal(hub.sinces[0], '');
    await sees(page, hub, 'Delete the made-up files?');
    assert.equal(hub.sinces.at(-1)!.startsWith('"'), true);
    assert.ok(hub.deltas >= 1);
    // A question that comes and one that goes.
    hub.change(items => [...items.filter(i => i.id !== 'third'), {...items[1]!, id: 'fourth', ask: {...items[1]!.ask, question: 'A fourth one?'}}]);
    await soon(page, card(page, 'fourth').waitFor());
    await card(page, 'third').waitFor({state: 'detached'});
    assert.equal(hub.asked.includes('?whole=1'), false);
  }));

test('after 10 minutes with changes the page compares, a right board goes on, and typed words are not taken for a difference', () =>
  open(async (page, hub) => {
    hub.change(items => void (items[0]!.answer = {answer: 'Monthly first — keep it as it is today', acked: null}));
    await soon(page, card(page, 'first').getByRole('button', {name: 'Change', exact: true}).click());
    await card(page, 'first').getByRole('textbox').fill('yearly, and the monthly price too');
    // The page puts the card with the words back into its own board; the hub's has none.
    hub.change(items => items.filter(i => i.id !== 'first'));
    await sees(page, hub, 'Changed once');
    await card(page, 'first').waitFor();
    await check(page, hub);
    assert.deepEqual(hub.differs, []);
    const from = hub.deltas;
    await sees(page, hub, 'Changed twice');
    assert.ok(hub.deltas > from);
    // The next one is 10 minutes later again.
    assert.equal(hub.asked.filter(query => query === '?whole=1').length, 1);
    assert.equal(await card(page, 'first').getByRole('textbox').inputValue(), 'yearly, and the monthly price too');
  }));

test('nothing is compared while the board is the one the hub sent whole', () =>
  open(async (page, hub) => {
    await page.clock.fastForward(TEN_MINUTES);
    await polled(page);
    await polled(page);
    assert.equal(hub.asked.includes('?whole=1'), false);
  }));

test('a wrong board is replaced at once and named once, nothing typed is lost, and no changes are asked for until a reload', () =>
  open(async (page, hub) => {
    const words = card(page, 'first').getByRole('textbox');
    await words.fill('yearly, and the monthly price too');
    // The change to the findings gets lost on the way.
    hub.spoil(delta => delta.forEach(change => delete change.set?.findings));
    hub.finds([]);
    await sees(page, hub, 'Changed once');
    await check(page, hub);
    await arrived(hub.differs, 1);
    const [{names}] = hub.differs as [{page: string; names: string[]}];
    assert.deepEqual(names, ['findings']);
    assert.equal(await words.inputValue(), 'yearly, and the monthly price too');
    assert.equal(await words.evaluate(field => field === document.activeElement), true);
    await page.getByText('nothing new for 2 hours').waitFor({state: 'detached'});

    const [asked, deltas] = [hub.asked.length, hub.deltas];
    await sees(page, hub, 'Changed twice');
    // Another view of the same page, and 10 minutes more: whole boards all the time.
    await page.evaluate(() => void (location.hash = 'tab=tasks'));
    await polled(page);
    await page.clock.fastForward(TEN_MINUTES);
    await polled(page);
    assert.deepEqual([...new Set(hub.sinces.slice(asked))], [null]);
    assert.deepEqual([hub.deltas, hub.differs.length], [deltas, 1]);
    hub.spoil(null);
    await page.reload();
    await soon(page, polled(page));
    assert.equal(hub.sinces.at(-1)!.startsWith('"'), true);
  }));

test('changes that do not fit bring the whole board at once', () =>
  open(async (page, hub) => {
    // Longer than the hub takes: cut between two characters and never within one.
    hub.spoil(delta => delta.push({at: ['state', `x${'\u{1F600}'.repeat(200)}`], set: {a: 1}}));
    await sees(page, hub, 'Changed once');
    await arrived(hub.differs, 1);
    assert.deepEqual(hub.differs[0]!.names, [`state/x${'\u{1F600}'.repeat(113)}`]);
    assert.equal(hub.sinces.at(-1), null);
  }));

/** Whole boards do not get through, as on a line too slow for them; all else does. */
const blockChecks = async (page: Page, failed: string[]) => {
  await page.route(/\/board\?.*whole=1/, route => {
    failed.push(route.request().url());
    return route.abort();
  });
};

test('a check that does not get through holds up no change, and a later one still compares', () =>
  open(async (page, hub) => {
    await sees(page, hub, 'Changed once');
    const failed: string[] = [];
    await blockChecks(page, failed);
    await page.clock.fastForward(TEN_MINUTES);
    await arrived(failed, 1);
    const from = hub.deltas;
    await sees(page, hub, 'Changed after the check');
    assert.ok(hub.deltas > from);
    for (let n = 0; n < 5; n++) await polled(page);
    assert.equal(failed.length, 1);
    await page.getByText(/^Live/).first().waitFor();
    await page.unroute(/\/board\?.*whole=1/);
    await check(page, hub);
    assert.deepEqual(hub.differs, []);
  }));

test('after a check that does not get through the hub keeps the page’s requests again, and a change comes with one', () =>
  open(async (page, hub) => {
    await sees(page, hub, 'Changed once');
    const failed: string[] = [];
    await blockChecks(page, failed);
    // The request kept now ends with a change; the next one is the check.
    await page.clock.fastForward(TEN_MINUTES);
    await sees(page, hub, 'Changed before the check');
    await soon(page, arrived(failed, 1));
    const from = hub.asked.length;
    await soon(page, (async () => {
      while (!hub.asked.slice(from).includes('?wait=20')) await new Promise(next => setTimeout(next, 20));
    })());
    assert.ok(hub.sinces.at(-1)!.startsWith('"'));
    const deltas = hub.deltas;
    await sees(page, hub, 'Changed after the check');
    assert.ok(hub.deltas > deltas);
    assert.equal(failed.length, 1);
  }, {keeps: true}));

test('a press during a check gives it up, and the board after the press comes without one', () =>
  open(async (page, hub) => {
    await sees(page, hub, 'Changed once');
    const checks: string[] = [];
    // Never answered.
    await page.route(/\/board\?.*whole=1/, route => void checks.push(route.request().url()));
    await page.clock.fastForward(TEN_MINUTES);
    await arrived(checks, 1);
    const from = hub.asked.length;
    await page.getByRole('button', {name: 'Start new'}).click();
    await page.getByRole('textbox', {name: 'What should the fleet do?'}).fill('Invented task');
    await page.getByRole('textbox', {name: 'What should the fleet do?'}).press('Control+Enter');
    await arrived(hub.tasks, 1);
    await sees(page, hub, 'Changed after the press');
    assert.equal(checks.length, 1);
    assert.ok(hub.sinces.slice(from).every(since => since?.startsWith('"')));
  }));

test('a hub that does not take the names is not asked again, and the page says nothing', () =>
  open(async (page, hub) => {
    let posts = 0;
    await page.route('**/board/differs', route => {
      posts++;
      return posts % 2 ? route.abort() : route.fulfill({status: 404});
    });
    hub.spoil(delta => delta.push({at: ['state', 'no such map'], set: {a: 1}}));
    await sees(page, hub, 'Changed once');
    await sees(page, hub, 'Changed twice');
    await page.clock.fastForward(TEN_MINUTES);
    await polled(page);
    assert.equal(posts, 1);
    await page.getByText(/^Live/).first().waitFor();
  }));

test('a tab that slept, over boards the hub no longer knows, ends with the hub’s board', () =>
  open(async (page, hub) => {
    await sees(page, hub, 'Changed once');
    hub.forget();
    ask(hub, 'second', 'Changed while it slept');
    hub.change(items => items.filter(i => i.id !== 'third'));
    await page.clock.fastForward(8 * 3600_000);
    await soon(page, card(page, 'second').getByText('Changed while it slept').first().waitFor());
    await card(page, 'third').waitFor({state: 'detached'});
    const from = hub.deltas;
    await sees(page, hub, 'Changed after it');
    assert.ok(hub.deltas > from);
    assert.deepEqual(hub.differs, []);
  }));

test('a hub that started again answers whole once and then with changes', () =>
  open(async (page, hub) => {
    await sees(page, hub, 'Changed once');
    hub.down = true;
    await soon(page, page.getByText(/^Last update · /).waitFor());
    hub.forget();
    hub.down = false;
    const from = hub.deltas;
    await sees(page, hub, 'Changed by the new one');
    assert.equal(hub.deltas, from);
    await sees(page, hub, 'Changed again');
    assert.ok(hub.deltas > from);
    assert.deepEqual(hub.differs, []);
  }));

test('a hub rolled back to one without since answers whole boards, and nothing is compared', () =>
  open(async (page, hub) => {
    await sees(page, hub, 'Changed once');
    hub.rollBack();
    const from = hub.deltas;
    await sees(page, hub, 'Changed by the older one');
    await page.clock.fastForward(TEN_MINUTES);
    await sees(page, hub, 'Changed later');
    assert.equal(hub.deltas, from);
    assert.deepEqual(hub.differs, []);
  }));
