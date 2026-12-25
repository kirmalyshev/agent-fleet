import {readFileSync} from 'node:fs';
// The part of the page the first screen does not need (#2090): when it is asked for, and what a
// person sees and can do while it is on its way, fails to come, or is another build's.
import assert from 'node:assert/strict';
import {test} from 'node:test';
import type {Page, Route} from 'playwright';
import {BOARD} from './fixture.ts';
import {TABS} from '../src/address.ts';
import {inbox} from './fakeHub.ts';
import {fakeHub} from './harness.ts';

/** What the hub sends as the late part; `undefined`: the page's own. */
let otherLate: string | undefined;
const OTHER = '/* agent-fleet late 0000000000000000 */\n';
const SEAT = {agent: 'agent:studio/acme/coordinator', role: 'root-coordinator', domain: null, host: 'studio', life: 'a', state: 'idle', reason: null};
/** The coordinator's own question: its card stands in the Inbox and beside its pane. */
const board = {...BOARD, inbox: [{...inbox()[0], id: 'q9'}]};
const hub = fakeHub(path => (path === '/board' ? board : path === '/board/panes' ? {panes: [SEAT]} : path === '/board/late.js' ? otherLate : undefined));

const DESK = {viewport: {width: 1440, height: 900}};
const LATE = '**/board/late.js';
const heading = (page: Page, name: string) => page.getByRole('heading', {level: 1, name});
/** Holds the late part back until it is let go. */
async function held(page: Page) {
  const waiting: Route[] = [];
  let isGone = false;
  await page.route(LATE, route => (isGone ? route.fallback() : void waiting.push(route)));
  return () => ((isGone = true), Promise.all(waiting.map(route => route.fallback())));
}
/** Moves the page's clock on until `seen`, for what is asked again after a while. */
async function until(page: Page, seen: () => Promise<boolean>) {
  for (const end = Date.now() + 20_000; !(await seen()) && Date.now() < end; ) await page.clock.runFor(1000);
  assert.ok(await seen());
}

test('the late part is asked for after the first board, and once', () => {
  hub.asked.length = 0;
  return hub.open('#tab=inbox&token=good', DESK, async page => {
    await heading(page, 'Inbox').waitFor();
    await until(page, async () => hub.asked.includes('/board/late.js'));
    assert.ok(hub.asked.indexOf('/board') < hub.asked.indexOf('/board/late.js'), hub.asked.join(' '));
    await page.getByRole('link', {name: /^Tree/}).click();
    await heading(page, 'Tree').waitFor();
    assert.equal(await page.locator('[data-late]').count(), 0);
    assert.equal(hub.asked.filter(path => path === '/board/late.js').length, 1);
  });
});

test('while it is on its way the frame says so, the last tab pressed wins, and Back works', () =>
  hub.open(
    '#tab=inbox&token=good',
    DESK,
    async page => {
    const go = await held(page);
    await page.evaluate(() => void (location.hash = 'flow'));
    await page.reload();
    await page.getByText('Loading Flow…').waitFor();
    await heading(page, 'Flow').waitFor();
    await page.getByRole('link', {name: /^Hosts/}).click();
    await page.getByRole('link', {name: /^Tree/}).click();
    await page.getByText('Loading Tree…').waitFor();
    await go();
    await page.locator('[data-late]').waitFor({state: 'detached'});
    await heading(page, 'Tree').waitFor();
    await page.goBack();
    await heading(page, 'Hosts').waitFor();
    await page.goBack();
    await heading(page, 'Flow').waitFor();
    },
    // Flow and Hosts ask for numbers this hub has none of.
    /status of 404/,
  ));

test('a load that fails or is cut says so and tries again, with no reload', () =>
  hub.open(
    '#tab=inbox&token=good',
    DESK,
    async page => {
      // The network is gone for it after the first screen, then answers badly, then is back.
      let how: 'cut' | 'bad' | 'ok' = 'cut';
      await page.route(LATE, route => (how === 'cut' ? route.abort() : how === 'bad' ? route.fulfill({status: 503}) : route.fallback()));
      await page.reload();
      await heading(page, 'Inbox').waitFor();
      let loads = 0;
      page.on('load', () => loads++);
      await page.getByRole('link', {name: /^Tree/}).click();
      await page.getByText('Tree did not load. Trying again.').waitFor();
      how = 'bad';
      await page.clock.runFor(4000);
      await page.getByText('Tree did not load. Trying again.').waitFor();
      how = 'ok';
      await until(page, async () => !(await page.locator('[data-late]').count()));
      assert.equal(loads, 0);
    },
    /status of 503|ERR_FAILED|access control/,
  ));

for (const [name, sent] of [['a hub with another build', OTHER], ['a hub from before the late part', undefined]] as const) {
  test(`${name} loads the page again, once, and then says so`, async () => {
    try {
      await hub.open(
        '#tab=inbox&token=good',
        DESK,
        async page => {
          if (sent) otherLate = sent;
          else await page.route(LATE, route => route.fulfill({status: 404}));
          let loads = 0;
          page.on('load', () => loads++);
          await page.getByRole('link', {name: /^Tree/}).click();
          await page.reload();
          await page.getByText('The hub serves a newer or older page.').waitFor();
          await page.clock.runFor(10_000);
          // The reload of this test, and the page's own, once.
          assert.equal(loads, 2);
          await page.getByRole('button', {name: 'Reload'}).waitFor();
        },
        /status of 404/,
      );
    } finally {
      otherLate = undefined;
    }
  });
}

test('another build never loads the page again over typed text', async () => {
  try {
    await hub.open('#tab=inbox&token=good', DESK, async page => {
      const go = await held(page);
      await page.reload();
      await page.getByRole('textbox').first().fill('half a thought');
      let loads = 0;
      page.on('load', () => loads++);
      otherLate = OTHER;
      await go();
      await page.clock.runFor(10_000);
      assert.equal(loads, 0);
      await page.getByRole('link', {name: /^Tree/}).click();
      await page.getByText('The hub serves a newer or older page.').waitFor();
    });
  } finally {
    otherLate = undefined;
  }
});

test('what the page’s stores hold is what a late part shows: there is one of each', () =>
  hub.open(
    '#tab=inbox&token=good',
    DESK,
    async page => {
      // A draft is kept by the page's store alone: no hub knows of it.
      await page.locator('[data-card="q9"]').getByRole('textbox').first().fill('one store, one draft');
      await page.evaluate(() => void (location.hash = 'panes/coordinator'));
      // The card beside the pane is folded or open, by what the room there allows.
      const beside = page.locator('[data-talk] [data-card="q9"]');
      const fold = page.locator('[data-talk]').getByRole('button', {name: 'Answer', exact: true});
      await beside.or(fold).first().waitFor();
      if (!(await beside.count())) await fold.click();
      await until(page, async () => (await beside.getByRole('textbox').first().inputValue()) === 'one store, one draft');
    },
    // The pane's socket has no hub behind it here.
    /status of 404|WebSocket/,
  ));

test('while it is on its way, an answer goes out and the board is asked again', () => {
  hub.asked.length = 0;
  return hub.open('#tab=inbox&token=good', DESK, async page => {
    const go = await held(page);
    let answered = 0;
    await page.route('**/board/answer', route => (answered++, route.fulfill({json: {}})));
    await page.reload();
    await page.locator('[data-card="q9"]').getByRole('button', {name: /^Yearly first/}).click();
    const polls = () => hub.asked.filter(path => path === '/board').length;
    const before = polls();
    await until(page, async () => answered === 1 && polls() > before);
    await go();
  });
});

test('an address that names a late tab asks for the late part at once, and once; Inbox does not', async () => {
  // index.html holds the names itself: they are the tabs but the two the first part draws.
  const names = /\^\(([a-z|]+)\)\$/.exec(readFileSync(new URL('../index.html', import.meta.url), 'utf8'))![1];
  assert.deepEqual(names.split('|'), TABS.filter(tab => tab !== 'inbox' && tab !== 'more'));
  for (const [hash, early] of [['#tab=flow&token=good', true], ['#panes/coordinator', true], ['#tab=inbox&token=good', false]] as const) {
    hub.asked.length = 0;
    await hub.open(
      '#tab=inbox&token=good',
      DESK,
      async page => {
        // The board is held back: only index.html can have asked by then.
        await page.route('**/board', () => {});
        const origin = new URL(page.url()).origin;
        // Away first, so that nothing the first visit still asks is counted.
        await page.goto('about:blank');
        hub.asked.length = 0;
        await page.goto(`${origin}/${hash}`);
        await page.waitForTimeout(1000);
        assert.equal(hub.asked.filter(path => path === '/board/late.js').length, early ? 1 : 0, hash);
      },
      /status of 404|WebSocket/,
    );
  }
});

// Without the parenthesis V8 skims a module and parses it again at its call: 180 ms of a phone's time on
// every visit (#2090). Nothing on screen shows its loss.
test('the built page and its late part hand each module to V8 in parentheses', () => {
  for (const file of ['board-next.html', 'board-late.js']) {
    const built = readFileSync(new URL(`../../src/${file}`, import.meta.url), 'utf8');
    const modules = [...built.matchAll(/__defined\["[^"]+"\]=(\(?)function\(require,module,exports\)/g)];
    assert.ok(modules.length, `${file} has no module`);
    assert.deepEqual(modules.filter(([, open]) => !open).length, 0, file);
  }
});
