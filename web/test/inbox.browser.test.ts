// The Inbox in a real browser, one test or more for each line of the acceptance list (#1253).
import assert from 'node:assert/strict';
import {availableParallelism} from 'node:os';
import {after, before, suite, test} from 'node:test';
import {chromium, type Browser, type BrowserContext, type Page} from 'playwright';
import {TABS} from '../src/address.ts';
import {freeze, pass, polled, soon} from './clock.ts';
import {arrived, fakeHub} from './fakeHub.ts';
import {unfold} from './harness.ts';

let browser: Browser;
before(async () => {
  browser = await chromium.launch();
});
after(() => browser.close());

type Hub = Awaited<ReturnType<typeof fakeHub>>;
type Run = (page: Page, hub: Hub, context: BrowserContext) => Promise<void>;

/** A signed-in Inbox on its own hub; fails on a script error or a policy violation. */
async function open(run: Run, {hash = '', width = 1440, height = 900, holdMs = 10_000, isRealClock = false, state = {} as Parameters<typeof fakeHub>[1]} = {}) {
  const hub = await fakeHub(holdMs, state);
  const context = await browser.newContext({viewport: {width, height}});
  const problems: string[] = [];
  context.on('weberror', error => problems.push(error.error().message));
  context.on('console', said => {
    if (/Content Security Policy/.test(said.text())) problems.push(said.text());
  });
  try {
    const page = await context.newPage();
    // Time runs as it does, and a test moves it on to what it would wait for.
    if (!isRealClock) await page.clock.install();
    await page.goto(`${hub.url}#tab=inbox&token=good`);
    await page.getByRole('heading', {level: 1, name: 'Inbox'}).waitFor();
    // The heading is there before the board is; the cards (a phone: the rows) come with it.
    await page.locator('[data-card], a[href^="#inbox/"]').first().waitFor();
    if (hash) await page.goto(hub.url + hash);
    await run(page, hub, context);
    assert.deepEqual(problems, []);
  } finally {
    await context.close();
    hub.close();
  }
}

const card = (page: Page, id: string) => page.locator(`[data-card="${id}"]`);
const option = (page: Page, id: string, name: string) => card(page, id).getByRole('button', {name: new RegExp(name)});
const focused = (page: Page) => page.evaluate(() => (document.activeElement as HTMLElement).dataset.card);
const inView = async (page: Page, id: string) => {
  const box = (await card(page, id).boundingBox())!;
  assert.ok(box.y >= -1 && box.y < page.viewportSize()!.height / 2, `${id} is at ${box.y}`);
};
/** Waits out the half second in which no answer is taken after the focus moved. */
const settle = (page: Page) => page.clock.runFor(600);

const LONG = `${'The import job keeps every old file, and the disk fills up. '.repeat(12)}Two ways: (1) keep them (2) drop them. Options: A) keep B) drop. Implement B?`;
const field = (page: Page) => page.getByRole('textbox', {name: 'What should the fleet do?'});
const sendTask = (page: Page) => page.locator('[data-give-task]').getByRole('button', {name: 'Send'});
const dialog = (page: Page) => page.getByRole('dialog', {name: 'What should the fleet do?'});
const startNew = async (page: Page) => {
  await page.getByRole('button', {name: 'Start new'}).click();
  await field(page).waitFor();
};
// Like the card that asked for it (#1498): a list, a written reference and long addresses.
const WALL = {
  question: 'Ask for reviews of these pull requests?',
  context: [
    '- acme/storefront-and-checkout#101 developer tool: also deletes old test databases',
    '- https://github.com/acme/storefront-and-checkout/pull/102 two-way sync: users edit fields, the other side gets the change',
    '- Build log: https://example.com/builds/storefront-and-checkout/2026/12/23/run-000000000001',
    'All are green and need one approval. This only asks for reviews; nothing merges.',
  ].join('\n'),
  options: ['Ask — both https://github.com/acme/storefront-and-checkout/pull/101', 'Wait'],
};

// Side by side: each test has its own hub and browser context.
suite('inbox', {concurrency: availableParallelism()}, () => {
  test('a change at the hub shows with the next poll, on the real clock', () =>
    open(
      async (page, hub) => {
        hub.change(items => void (items[1].ask.context = 'Changed meanwhile.'));
        await card(page, 'second').getByText('Changed meanwhile.').waitFor({timeout: 10_000});
      },
      {isRealClock: true},
    ));

  test('the worktrees from before the fleet: three by name, and "and N more" opens every path (#2968)', () =>
    open(async (page, hub) => {
      const names = ['login', 'cart', 'search', 'invoices', 'emails'];
      hub.change(items => {
        items[0].ask.cause = 'ownerless@studio/before-fleet';
        items[0].ask.context = `Their commits are pushed.\n\n${names.map(n => `- ${n}: /code/worktrees/${n}`).join('\n')}`;
      });
      const shown = card(page, 'first');
      const more = shown.getByRole('button', {name: 'and 2 more'});
      await soon(page, more.waitFor());
      assert.equal(await shown.getByText('search', {exact: true}).count(), 1);
      assert.equal(await shown.getByText('/code/worktrees/', {exact: false}).filter({visible: true}).count(), 0);
      await more.click();
      await soon(page, shown.getByRole('button', {name: 'all 5'}).waitFor());
      for (const n of names) await soon(page, shown.getByText(`/code/worktrees/${n}`, {exact: true}).waitFor());
    }));

  test('line 1: only decisions, each once, with no finding and no warning', () =>
    open(async page => {
      for (const id of ['first', 'second', 'third']) assert.equal(await card(page, id).count(), 1);
      assert.equal(await page.locator('[data-card]').count(), 3);
      assert.equal(await page.getByRole('alert').count(), 0);
    }));

  for (const width of [1440, 2529]) {
    test(`lines 2 and 13: one column and nothing over an edge at ${width} px`, () =>
      open(
        async page => {
          await card(page, 'first').getByRole('img', {name: /pricing-pages/}).waitFor();
          const boxes = await page.locator('[data-card]').evaluateAll(cards => cards.map(c => c.getBoundingClientRect().toJSON()));
          assert.equal(new Set(boxes.map(b => Math.round(b.x))).size, 1);
          assert.ok(boxes.every(b => b.width <= 760 && b.right <= width));
          const over = () =>
            [...document.querySelectorAll<HTMLElement>('[data-card] *, body > * *')].flatMap(node => {
              const box = node.getBoundingClientRect();
              const inside = node.closest('[data-card]')?.getBoundingClientRect();
              if (!box.width || !box.height || node.closest('dialog, [popover]') || getComputedStyle(node).position === 'absolute') return [];
              return box.right > innerWidth + 1 || (inside && (box.right > inside.right + 1 || box.left < inside.left - 1)) ? [node.outerHTML.slice(0, 160)] : [];
            });
          assert.deepEqual(await page.evaluate(over), []);
          const clipped = () =>
            [...document.querySelectorAll<HTMLElement>('[data-card] button, [data-card] button *')].flatMap(node =>
              node.clientWidth > 1 && getComputedStyle(node).overflowX === 'hidden' && node.scrollWidth > node.clientWidth ? [node.textContent!] : [],
            );
          await option(page, 'first', 'Something else').click();
          await card(page, 'first').getByLabel('What should change?').fill('a long note, long enough to take the whole line and more of the folded card');
          await card(page, 'first').getByRole('button', {name: 'Send with this note'}).click();
          await card(page, 'first').getByRole('button', {name: 'Undo'}).waitFor();
          assert.deepEqual(await page.evaluate(over), []);
          assert.deepEqual(await page.evaluate(clipped), []);
        },
        {width},
      ));
  }

  for (const width of [1440]) {
    test(`a long link wraps inside its card, its mark beside its end, at ${width} px (#1363)`, () =>
      open(
        async (page, hub) => {
          const url = `http://example.com/${'a'.repeat(71)}`;
          hub.change(items => {
            items[0].ask.context = `Read ${url}`;
          });
          const link = card(page, 'first').locator(`a[href="${url}"]`);
          await soon(page, link.waitFor());
          const at = await link.evaluate(a => {
            const range = document.createRange();
            range.selectNodeContents(a.querySelector('span[style]')!.firstChild!);
            const last = range.getBoundingClientRect();
            const mark = a.querySelector('svg')!.getBoundingClientRect();
            range.selectNodeContents(a);
            return {
              past: Math.max(...[...range.getClientRects()].map(r => r.right)) - a.closest('[data-card]')!.getBoundingClientRect().right,
              gap: mark.left - last.right,
              drop: (mark.top + mark.bottom - last.top - last.bottom) / 2,
            };
          });
          assert.ok(at.past <= 0 && Math.abs(at.gap) < 6 && Math.abs(at.drop) < 6, JSON.stringify(at));
        },
        {width},
      ));
  }

  test('line 4: an option that asks for a note is never sent empty; Esc and the button go back', () =>
    open(async (page, hub) => {
      await option(page, 'first', 'Something else').click();
      const note = card(page, 'first').getByLabel('What should change?');
      await note.waitFor();
      assert.ok(await note.evaluate(field => field === document.activeElement));
      const send = card(page, 'first').getByRole('button', {name: 'Send with this note'});
      assert.ok(await send.isDisabled());
      await note.fill('   ');
      assert.ok(await send.isDisabled());
      await page.keyboard.press('Escape');
      await option(page, 'first', 'Something else').click();
      await card(page, 'first').getByRole('button', {name: 'Back to the options'}).click();
      assert.equal(hub.posts.length, 0);
      await option(page, 'first', 'Something else').click();
      await note.fill('show both');
      await send.click();
      await card(page, 'first').getByRole('button', {name: 'Undo'}).waitFor();
      assert.equal(hub.posts[0].answer, 'Something else — say what to change — show both');
    }));

  test('line 5: the focus goes to the next open card, and stays after the deadline and a refresh', () =>
    open(
      async (page, hub) => {
        await freeze(page, hub);
        await option(page, 'first', 'Yearly first').click();
        await card(page, 'first').getByRole('button', {name: 'Undo'}).waitFor();
        assert.equal(await focused(page), 'second');
        await inView(page, 'second');
        await pass(page, hub, 9_900);
        await card(page, 'first').getByText('Undo for 1 s.', {exact: false}).waitFor();
        assert.equal(hub.delivered.length, 0);
        await pass(page, hub, 100);
        assert.equal(hub.delivered.length, 1);
        await soon(page, card(page, 'first').getByText(/^Answered: Yearly first/).waitFor());
        // The answered card has moved to "Answered": the page did not follow it.
        await inView(page, 'second');
        assert.equal(await focused(page), 'second');
        hub.change(items => {
          items.push({id: 'fourth', blocks: true, ask: {by: 'agent:mini/acme/x', question: 'A newer one?', since: new Date().toISOString()}});
        });
        await soon(page, card(page, 'fourth').waitFor());
        assert.equal(await focused(page), 'second');
        await inView(page, 'second');
      },
      {holdMs: 10_000, height: 500},
    ));

  test('line 7: a failed Undo does not leave the card on its way for good', () =>
    open(
      async (page, hub) => {
        await freeze(page, hub);
        await option(page, 'first', 'Yearly first').click();
        const undo = card(page, 'first').getByRole('button', {name: 'Undo'});
        await undo.waitFor();
        hub.unreachable = true;
        await undo.click();
        await card(page, 'first').getByText(/Undo did not reach the hub/).waitFor();
        await pass(page, hub, 5_900);
        assert.equal(hub.delivered.length, 0);
        await pass(page, hub, 100);
        assert.equal(hub.delivered.length, 1);
        await soon(page, card(page, 'first').getByText(/^Answered: Yearly first/).waitFor());
      },
      {holdMs: 6000},
    ));

  test('line 5: past the last card the focus goes up, and with none left one line says so', () =>
    open(async page => {
      await option(page, 'third', 'Publish').click();
      assert.equal(await focused(page), 'first');
      await settle(page);
      await page.keyboard.press('1');
      await card(page, 'first').getByRole('button', {name: 'Undo'}).waitFor();
      assert.equal(await focused(page), 'second');
      await settle(page);
      await page.keyboard.press('2');
      await page.getByText('Nothing else is waiting for you.').waitFor();
    }));

  test('line 5: keys on the focused card choose; Enter opens the field; typing chooses nothing', () =>
    open(async (page, hub) => {
      await card(page, 'second').focus();
      await page.keyboard.press('Enter');
      assert.equal(await page.evaluate(() => document.activeElement?.tagName), 'TEXTAREA');
      await page.keyboard.type('12');
      assert.equal(hub.posts.length, 0);
      await card(page, 'second').focus();
      await page.keyboard.press('2');
      await card(page, 'second').getByRole('button', {name: 'Undo'}).waitFor();
      assert.equal(hub.posts[0].answer, 'Keep them — ask again in January — 12');
    }));

  test('⌘/Ctrl+Enter sends what is typed, from the field or the card; Enter alone does not', () =>
    open(async (page, hub) => {
      await card(page, 'second').focus();
      await page.keyboard.press('Control+Enter');
      assert.equal(hub.posts.length, 0, 'nothing is typed');
      await page.keyboard.press('Enter');
      await page.keyboard.type('keep');
      await page.keyboard.press('Enter');
      await page.keyboard.type('them');
      assert.equal(hub.posts.length, 0);
      await page.keyboard.press('Meta+Enter');
      await card(page, 'second').getByRole('button', {name: 'Undo'}).waitFor();
      assert.equal(hub.posts[0].answer, 'keep\nthem');
      await settle(page);
      await card(page, 'third').locator('textarea').fill('later');
      await card(page, 'third').focus();
      await page.keyboard.press('Control+Enter');
      await card(page, 'third').getByRole('button', {name: 'Undo'}).waitFor();
      assert.equal(hub.posts[1].answer, 'later');
    }));

  test('typed words are said to go with a pressed option', () =>
    open(async page => {
      await card(page, 'first').getByRole('button', {name: /Yearly first/}).waitFor();
      await card(page, 'first').getByRole('textbox').fill('after the backup');
      await card(page, 'first').getByText('Your words below go with your choice:').waitFor();
    }));

  test('line 6: each card names the lead with its work, or says none is named', () =>
    open(async page => {
      const first = card(page, 'first');
      await first.getByText('pricing-page-and-plan-compari', {exact: true}).waitFor();
      await first.getByText('son-lead', {exact: true}).waitFor();
      await first.getByText('Pricing page: monthly and yearly plans').waitFor();
      assert.equal(await first.getByRole('link', {name: /#88/}).getAttribute('href'), 'https://github.com/acme/storefront-and-checkout/issues/88');
      assert.equal(await card(page, 'third').getByText('lead not named').count(), 0);
    }));

  test('line 7: a press is saved at once: reload or close in the same second and it is there, with Undo', () =>
    open(async (page, hub, context) => {
      await option(page, 'first', 'Yearly first').click();
      await page.reload();
      await card(page, 'first').getByText(/You chose .*Yearly first.* Undo for \d+ s\./).waitFor();
      await card(page, 'first').getByRole('button', {name: 'Undo'}).click();
      await option(page, 'first', 'Monthly first').waitFor();
      assert.equal(hub.item('first').pending, null);
      await settle(page);
      await option(page, 'first', 'Monthly first').click();
      await page.close();
      const next = await context.newPage();
      await next.goto(`${hub.url}#inbox`);
      await card(next, 'first').getByText(/Monthly first/).waitFor();
      assert.equal(hub.item('first').pending?.answer, 'Monthly first — keep it as it is today');
    }));

  test('line 7: a draft in each of two tabs: neither tab wipes the other (#2714)', () =>
    open(async (page, hub, context) => {
      const other = await context.newPage();
      await other.goto(`${hub.url}#inbox`);
      await card(other, 'third').locator('textarea').waitFor();
      await startNew(page);
      await field(page).fill('tidy the release notes');
      await card(other, 'third').locator('textarea').fill('later');
      await page.reload();
      await other.reload();
      for (const tab of [page, other]) {
        assert.equal(await card(tab, 'third').locator('textarea').inputValue(), 'later');
        await startNew(tab);
        assert.equal(await field(tab).inputValue(), 'tidy the release notes');
      }
    }, {isRealClock: true}));

  test('line 7: no text asks to wait, and no button signs off on the question (#1964)', () =>
    open(async (page, hub) => {
      assert.equal(await card(page, 'second').getByRole('button', {name: /Approv/}).count(), 0);
      await option(page, 'second', 'Keep them').click();
      await card(page, 'second').getByText(/You chose/).waitFor();
      assert.equal(hub.posts[0].approve, false);
      assert.equal(await page.getByText(/wait \d|please wait|Sending in/i).count(), 0);
    }));

  test('line 7: an Undo after the hub sent it is refused and says so', () =>
    open(
      async (page, hub) => {
        await option(page, 'first', 'Yearly first').click();
        const undo = card(page, 'first').getByRole('button', {name: 'Undo'});
        await undo.waitFor();
        // The hub sends before the page hears of it: no poll, one already open included, is answered
        // until Undo is pressed, or it could bring the sent answer and take the button away.
        const release = hub.holdBoard();
        hub.send('first');
        await undo.click();
        release();
        await card(page, 'first').getByText(/Undo came too late/).waitFor();
      },
      // The page's own countdown is not what takes Undo away here.
      {holdMs: 600_000},
    ));

  test('line 7: two devices: the first wins and the second sees its answer', () =>
    open(async (page, hub) => {
      const item = hub.item('first');
      // The other device's press, which this page has not polled yet.
      item.pending = {answer: 'Monthly first — keep it as it is today', approve: false, held: 'other', until: new Date(Date.now() + 10_000).toISOString()};
      await option(page, 'first', 'Yearly first').click();
      await card(page, 'first').getByText(/Monthly first/).waitFor();
      assert.equal(hub.item('first').pending?.held, 'other');
    }));

  test('line 7: a press that cannot reach the hub says so, keeps the choice over a reload, and retries as itself', () =>
    open(async (page, hub) => {
      hub.unreachable = true;
      await option(page, 'first', 'Yearly first').click();
      const failed = card(page, 'first').getByText('Not saved: The hub is unreachable.');
      await failed.waitFor();
      assert.ok((await failed.boundingBox())!.y > (await option(page, 'first', 'Yearly first').boundingBox())!.y, 'at the foot, by the press');
      await page.reload();
      await card(page, 'first').getByText(/Your choice is kept: .*Yearly first/).waitFor();
      hub.unreachable = false;
      await card(page, 'first').getByRole('button', {name: 'Try again'}).click();
      await card(page, 'first').getByRole('button', {name: 'Undo'}).waitFor();
      assert.equal(hub.posts.length, 1);
      assert.match(String(hub.posts[0].press), /^[0-9a-f]{32}$/);
      assert.equal(hub.posts[0].hold, true);
    }));

  test('line 7: a changed answer names the one it replaces; Keep it changes nothing', () =>
    open(async (page, hub) => {
      hub.change(items => void (items[0].answer = {answer: 'Monthly first — keep it as it is today', acked: null}));
      await soon(page, card(page, 'first').getByRole('button', {name: 'Change', exact: true}).click());
      await card(page, 'first').getByRole('button', {name: 'Keep it', exact: true}).click();
      await card(page, 'first').getByRole('button', {name: 'Change', exact: true}).click();
      await option(page, 'first', 'Yearly first').click();
      await card(page, 'first').getByRole('button', {name: 'Undo'}).waitFor();
      assert.equal(hub.posts[0].replaces, 'Monthly first — keep it as it is today');
    }));

  test('line 7: a changed answer stays folded once the hub sends it; Undo of a change brings the old one back', () =>
    open(
      async (page, hub) => {
        hub.change(items => void (items[0].answer = {answer: 'Monthly first — keep it as it is today', acked: null}));
        const change = card(page, 'first').getByRole('button', {name: 'Change', exact: true});
        await soon(page, change.click());
        await option(page, 'first', 'Yearly first').click();
        await card(page, 'first').getByRole('button', {name: 'Undo'}).click();
        await card(page, 'first').getByText(/^Answered: Monthly first/).waitFor();
        await change.click();
        await settle(page);
        await freeze(page, hub);
        await option(page, 'first', 'Yearly first').click();
        await card(page, 'first').getByText('Undo for 6 s.', {exact: false}).waitFor();
        await pass(page, hub, 5_900);
        assert.equal(hub.delivered.length, 0);
        await pass(page, hub, 100);
        assert.equal(hub.delivered.length, 1);
        await soon(page, card(page, 'first').getByText(/^Answered: Yearly first/).waitFor());
        await polled(page);
        assert.equal(await card(page, 'first').getAttribute('data-open'), null);
        assert.equal(hub.delivered.length, 1);
      },
      {holdMs: 6000},
    ));

  test('line 7: an Undo the hub took, with its reply lost, leaves the question open', () =>
    open(async (page, hub) => {
      await option(page, 'first', 'Yearly first').click();
      const undo = card(page, 'first').getByRole('button', {name: 'Undo'});
      await undo.waitFor();
      await polled(page);
      await page.route('**/board/undo', async route => {
        await route.fetch();
        await route.abort();
      });
      await undo.click();
      await soon(page, option(page, 'first', 'Yearly first').waitFor());
      assert.equal(hub.item('first').pending, null);
    }));

  /** `first` answered and being changed with typed words; then the hub lists it no longer. */
  const typeThenDrop = async (page: Page, hub: Hub) => {
    hub.change(items => void (items[0].answer = {answer: 'Monthly first — keep it as it is today', acked: null}));
    await soon(page, card(page, 'first').getByRole('button', {name: 'Change', exact: true}).click());
    await card(page, 'first').getByRole('textbox').fill('yearly, but say the monthly price too');
    hub.change(items => items.filter(item => item.id !== 'first'));
    await polled(page);
  };
  const words = (page: Page) => card(page, 'first').getByRole('textbox').inputValue();

  test('#3114: a card that leaves the board while its change is typed stays with the words, and is not counted', () =>
    open(async (page, hub) => {
      await typeThenDrop(page, hub);
      assert.equal(await words(page), 'yearly, but say the monthly price too');
      // The two open ones.
      await page.waitForFunction(() => document.title.startsWith('(2) '));
      await card(page, 'first').getByRole('button', {name: 'Keep it', exact: true}).click();
      await card(page, 'first').waitFor({state: 'detached'});
    }));

  test('#3114: the words and their card are still there after a reload, and go once emptied', () =>
    open(async (page, hub) => {
      await typeThenDrop(page, hub);
      await page.reload();
      await card(page, 'first').waitFor();
      await polled(page);
      assert.equal(await words(page), 'yearly, but say the monthly price too');
      await card(page, 'first').getByRole('textbox').fill('');
      // With the caret still in it the card stays, over a board read too.
      await polled(page);
      assert.equal(await words(page), '');
      await card(page, 'first').getByRole('textbox').pressSequentially('anew');
      assert.equal(await words(page), 'anew');
      await card(page, 'first').getByRole('textbox').fill('');
      await card(page, 'first').getByRole('textbox').blur();
      await card(page, 'first').waitFor({state: 'detached'});
    }));

  test('#3114: a change the hub refuses on a card it no longer lists shows its words and keeps the typed text', () =>
    open(async (page, hub) => {
      await typeThenDrop(page, hub);
      await page.route('**/board/answer', route => route.fulfill({status: 400, json: {error: 'no open ask first'}}));
      await settle(page);
      await card(page, 'first').getByRole('button', {name: 'Send my words'}).click();
      await card(page, 'first').getByText('Not saved: no open ask first').waitFor();
      await polled(page);
      assert.equal(await words(page), 'yearly, but say the monthly price too');
    }));

  test('#3114: a change sent on a card the hub no longer lists takes the card with it', () =>
    open(async (page, hub) => {
      // The hub of the test forgets the card altogether, so it takes the press here.
      await page.route('**/board/answer', route => route.fulfill({status: 200, json: {}}));
      await typeThenDrop(page, hub);
      await settle(page);
      await card(page, 'first').getByRole('button', {name: 'Send my words'}).click();
      await card(page, 'first').waitFor({state: 'detached'});
    }));

  test('#3114: a first answer that did not reach the hub keeps its card though the board lists it no longer', () =>
    open(async (page, hub) => {
      await page.route('**/board/answer', route => route.abort());
      await settle(page);
      await card(page, 'first').getByRole('button', {name: /Monthly first/}).click();
      await card(page, 'first').getByText('Not saved: The hub is unreachable.').waitFor();
      // Answered elsewhere, and long over before this page's next read.
      hub.change(items => items.filter(item => item.id !== 'first'));
      await polled(page);
      await card(page, 'first').getByText('Your choice is kept:').waitFor();
      // The two open ones.
      await page.waitForFunction(() => document.title.startsWith('(2) '));
      await page.reload();
      await card(page, 'first').getByText('Not saved: The hub is unreachable.').waitFor();
      await polled(page);
      await card(page, 'first').getByRole('button', {name: 'Discard'}).click();
      await card(page, 'first').waitFor({state: 'detached'});
    }));

  /** `first` answered and being changed with typed words; then the hub's board leaves it out. */
  const typeThenHide = async (page: Page, hub: Hub) => {
    hub.change(items => void (items[0].answer = {answer: 'Monthly first — keep it as it is today', acked: null}));
    await soon(page, card(page, 'first').getByRole('button', {name: 'Change', exact: true}).click());
    await card(page, 'first').getByRole('textbox').fill('yearly, but say the monthly price too');
    hub.hideOver('first');
    await polled(page);
  };
  const send = async (page: Page) => {
    await settle(page);
    await card(page, 'first').getByRole('button', {name: 'Send my words'}).click();
  };

  test('#3114: another tab does not drop the card of a press it cannot know of', () =>
    open(async (page, hub, context) => {
      const other = await context.newPage();
      await other.clock.install();
      await other.goto(`${hub.url}#tab=inbox&token=good`);
      await card(other, 'second').waitFor();
      await page.route('**/board/answer', route => route.fulfill({status: 400, json: {error: 'no open ask first'}}));
      await typeThenHide(page, hub);
      await send(page);
      await card(page, 'first').getByText('Not saved: no open ask first').waitFor();
      for (const text of ['Changed meanwhile.', 'And again.']) {
        hub.change(items => void (items[1].ask.context = text));
        await soon(other, card(other, 'second').getByText(text).waitFor());
      }
      await polled(page);
      await card(page, 'first').getByText('Not saved: no open ask first').waitFor();
      await page.reload();
      await card(page, 'first').getByText('Not saved: no open ask first').waitFor();
      assert.equal(await words(page), 'yearly, but say the monthly price too');
    }));

  test('#3114: a copy has no pending answer: words stay in their field when the page missed the sending', () =>
    open(async (page, hub) => {
      hub.change(items => void (items[0].answer = {answer: 'Monthly first — keep it as it is today', acked: null}));
      await soon(page, card(page, 'first').getByRole('button', {name: 'Change', exact: true}).click());
      await card(page, 'first').getByRole('textbox').fill('yearly, but say the monthly price too');
      // Another device's answer is pending; the page sees that, and not what came of it.
      hub.change(items => void (items[0].pending = {answer: 'Yearly first', approve: false, held: 'h9', until: new Date(Date.now() + 5000).toISOString()}));
      await card(page, 'second').waitFor();
      await polled(page);
      hub.change(items => items.filter(item => item.id !== 'first'));
      await polled(page);
      assert.equal(await words(page), 'yearly, but say the monthly price too');
      assert.equal(await card(page, 'first').getByRole('button', {name: 'Undo'}).count(), 0);
    }));

  test('#3114: a held change keeps its card and Undo until a board says what came of it', () =>
    open(async (page, hub) => {
      await typeThenHide(page, hub);
      const release = hub.holdBoard();
      await send(page);
      await arrived(hub.posts, 1);
      const undo = card(page, 'first').getByRole('button', {name: 'Undo'});
      await undo.waitFor();
      // No board was read since the press: the card is there all the same.
      await page.clock.runFor(1000);
      assert.equal(await undo.count(), 1);
      release();
      await polled(page);
      assert.equal(await undo.count(), 1);
      hub.send('first');
      await soon(page, card(page, 'first').waitFor({state: 'detached'}));
    }));

  test('#3114: a held change the board never lists goes with the first board asked for after the reply', () =>
    open(async (page, hub) => {
      await page.route('**/board/answer', route => route.fulfill({status: 200, json: {held: 'h9', until: new Date(Date.now() + 60_000).toISOString()}}));
      await typeThenHide(page, hub);
      await send(page);
      await soon(page, card(page, 'first').waitFor({state: 'detached'}));
    }));

  test('line 8: a half-typed note keeps its text and caret across a refresh, and its text across a reload', () =>
    open(async (page, hub) => {
      await option(page, 'first', 'Something else').click();
      const note = card(page, 'first').getByLabel('What should change?');
      await note.fill('show both side by side');
      await note.evaluate((field: HTMLTextAreaElement) => field.setSelectionRange(4, 4));
      hub.change(items => void (items[1].ask.context = 'Changed meanwhile.'));
      await soon(page, card(page, 'second').getByText('Changed meanwhile.').waitFor());
      assert.deepEqual(await note.evaluate((field: HTMLTextAreaElement) => [field.value, field.selectionStart, field === document.activeElement]), ['show both side by side', 4, true]);
      await page.reload();
      await note.waitFor();
      assert.equal(await note.inputValue(), 'show both side by side');
      assert.equal(hub.posts.length, 0);
    }));

  test('line 9: context keeps its paragraphs; a picture is as wide as the card and opens full size', () =>
    open(async page => {
      const first = card(page, 'first');
      const above = (await first.getByText(/^Both versions are built/).boundingBox())!;
      const below = (await first.getByText(/^Nothing is public/).boundingBox())!;
      assert.ok(below.y > above.y + above.height + 4);
      const picture = first.getByRole('img', {name: /pricing-pages/});
      await picture.waitFor();
      assert.ok((await picture.boundingBox())!.width > 600);
      await picture.click();
      await page.getByRole('dialog').getByRole('img').waitFor();
    }));

  test('what an asker writes stays text, its links open safely, and one option is marked', () =>
    open(async (page, hub) => {
      hub.change(() => {
        hub.item('first')!.ask.context = 'A <img src=x onerror=alert(1)> tag, javascript:alert(1), http://[::1] and https://example.com/a';
      });
      const first = card(page, 'first');
      await soon(page, first.getByText(/<img src=x onerror=alert\(1\)>/).waitFor());
      assert.equal(await first.locator('img[src=x], a[href^="javascript:"]').count(), 0);
      const link = first.locator('a[href="https://example.com/a"]');
      assert.equal(await link.getAttribute('target'), '_blank');
      assert.match((await link.getAttribute('rel'))!, /noopener/);
      assert.equal(await first.getByRole('button', {name: /recommended/}).count(), 1);
      await first.getByText('the saving is shown next to the price').waitFor();
    }));

  test('line 10: a card has its address: it is scrolled to, focused, and a reload lands on it', () =>
    open(
      async page => {
        assert.equal(await focused(page), 'third');
        await inView(page, 'third');
        await page.reload();
        await card(page, 'third').waitFor();
        await polled(page);
        assert.equal(await focused(page), 'third');
        await inView(page, 'third');
        await page.goto(page.url().replace('third', 'gone'));
        await page.getByRole('heading', {level: 1, name: 'Inbox'}).waitFor();
        assert.equal(await page.getByRole('alert').count(), 0);
      },
      {hash: '#inbox/third', height: 500},
    ));

  test("line 10: each tab's scroll comes back, on Back and on reload", () =>
    open(
      async page => {
        const at = () => card(page, 'second').evaluate(c => Math.round(c.getBoundingClientRect().top));
        await card(page, 'second').evaluate(c => c.scrollIntoView());
        await page.waitForTimeout(100);
        const was = await at();
        await unfold(page);
        await page.getByRole('link', {name: /^Kanban/}).click();
        await page.getByRole('heading', {level: 1, name: 'Kanban'}).waitFor();
        await page.goBack();
        await card(page, 'second').waitFor();
        assert.equal(await at(), was);
        await page.reload();
        await card(page, 'second').waitFor();
        assert.equal(await at(), was);
      },
      {height: 500},
    ));

  test('line 12: one highlighted number, and it counts what waits', async () => {
    await open(async page => {
      const inbox = page.getByRole('link', {name: /^Inbox/});
      await inbox.filter({hasText: '3'}).waitFor();
      await option(page, 'first', 'Yearly first').click();
      await card(page, 'first').getByRole('button', {name: 'Undo'}).waitFor();
      await inbox.filter({hasText: '2'}).waitFor();
    });
  });


  test('a long question is body text under its task title, and the folded card says only the title (#1415)', () =>
    open(async (page, hub) => {
      hub.change(items => {
        items[2].ask = {...items[2].ask, question: LONG, task: 'task:acme/shop#9'};
      });
      const third = card(page, 'third');
      await soon(page, third.getByRole('heading', {level: 2, name: 'acme/shop#9'}).waitFor());
      await third.getByText('keep them', {exact: false}).first().waitFor();
      const asks = third.getByText('Implement B?', {exact: true});
      assert.equal(await asks.evaluate(node => getComputedStyle(node).fontWeight), '700');
      await option(page, 'third', 'Publish').click();
      await third.getByRole('button', {name: 'Undo'}).waitFor();
      assert.equal(await third.getByText('The import job').count(), 0);
    }));

  test("a gone asker's question goes under its own last heading unless it blocks work (#1415)", () =>
    open(async (page, hub) => {
      hub.change(items => {
        items[0].gone = {to: 'agent:studio/acme/coordinator'};
        items[1].gone = {to: null, finished: true};
      });
      await soon(page, page.getByRole('heading', {name: 'The agent that asked is gone'}).waitFor());
      const order = await page.locator('[data-card]').evaluateAll(cards => cards.map(c => (c as HTMLElement).dataset.card));
      assert.deepEqual(order, ['first', 'third', 'second']);
      await card(page, 'first').getByText('gets your answer').waitFor();
      await card(page, 'second').getByText('your answer waits for a coordinator. The task is finished.', {exact: false}).waitFor();
      await page.getByText('What blocks work comes first.').waitFor();
    }));


  for (const width of [390, 1280]) {
    test(`#1535: Start new is on every tab, takes the focus, and the task is followed to read at ${width} px`, () =>
      open(
        async (page, hub) => {
          assert.equal(await field(page).count(), 0, 'an Inbox with questions has no field of its own');
          for (const tab of TABS.filter(t => t !== 'more' || width < 768)) {
            await page.goto(`${hub.url}#${tab}`);
            await startNew(page);
            await page.waitForFunction(() => document.activeElement?.tagName === 'TEXTAREA');
            await page.keyboard.press('Escape');
            await dialog(page).waitFor({state: 'detached'});
          }
          await page.goto(`${hub.url}#tree`);
          await startNew(page);
          assert.ok(await sendTask(page).isDisabled(), 'nothing to send');
          await page.keyboard.type('1');
          await page.keyboard.press('Enter');
          await page.keyboard.type('and the second line');
          assert.equal(hub.tasks.length, 0, 'Enter makes a new line');
          assert.equal(hub.posts.length, 0, 'a digit answers no question');
          await field(page).press('Control+Enter');
          const sent = page.locator('[data-given]');
          // The window goes once the hub has the task, and says so.
          await dialog(page).waitFor({state: 'detached'});
          await page.getByText('Sent to the coordinator. You find it at the bottom of the Inbox.').first().waitFor();
          await page.goto(`${hub.url}#inbox`);
          await sent.getByText(/^sent ·/).first().waitFor();
          assert.deepEqual(hub.tasks.map(t => t.text), ['1\nand the second line']);
          for (const [state, line] of [['late', 'longer than a doorbell takes'], ['delivered', 'delivered ·']] as const) {
            hub.given(g => void (g.sent[0].state = state));
            await soon(page, sent.getByText(new RegExp(line)).waitFor());
          }
          await page.getByRole('heading', {name: 'Sent to the coordinator'}).waitFor();
          hub.given(g => void (g.sent[0].state = 'read'));
          await soon(page, sent.getByText(/^read by the coordinator ·/).waitFor());
          assert.equal(await field(page).count(), 0);
          assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
        },
        {width},
      ));

    test(`#1535: an empty Inbox is the prompt, and keeps it under the person typing at ${width} px`, () =>
      open(
        async (page, hub) => {
          const items = ['first', 'second', 'third'].map(id => hub.item(id)!);
          hub.change(() => []);
          await soon(page, field(page).waitFor());
          await page.getByText('Nothing waits for you.').waitFor();
          assert.equal(await page.getByText(/blockers first|Nothing is waiting/).count(), 0);
          assert.equal(await page.getByRole('button', {name: 'Start new'}).count(), 0, 'the page is the prompt already');
          await field(page).click();
          await page.keyboard.type('tidy the');
          hub.change(() => items);
          await soon(page, page.locator('[data-card="first"], a[href="#inbox/first"]').first().waitFor());
          await page.keyboard.type(' release notes');
          assert.equal(await field(page).inputValue(), 'tidy the release notes');
          await page.getByRole('heading', {level: 1, name: 'Inbox'}).click();
          await field(page).waitFor({state: 'detached'});
          await startNew(page);
          assert.equal(await field(page).inputValue(), 'tidy the release notes', 'the same kept text');
        },
        {width},
      ));

    test(`#1535: an example fills the field with the cursor at its end and sends nothing at ${width} px`, () =>
      open(
        async (page, hub) => {
          await startNew(page);
          const example = page.getByRole('button', {name: 'Review the open pull requests'});
          await example.click();
          await page.waitForFunction(() => document.activeElement?.tagName === 'TEXTAREA');
          await page.keyboard.type(' today');
          assert.equal(await field(page).inputValue(), 'Review the open pull requests today');
          assert.equal(await example.count(), 0, 'the examples go when there is text');
          assert.equal(hub.tasks.length, 0);
          await field(page).fill('');
          await example.waitFor();
        },
        {width},
      ));

    test(`#1496: with no coordinator the prompt says so and keeps the text at ${width} px`, () =>
      open(
        async (page, hub) => {
          hub.given(g => void (g.coordinator = null));
          await startNew(page);
          await soon(page, page.getByText('No coordinator is up.').waitFor());
          await field(page).fill('tidy the release notes');
          assert.ok(await sendTask(page).isDisabled());
          await field(page).press('Meta+Enter');
          await page.reload();
          await startNew(page);
          assert.equal(await field(page).inputValue(), 'tidy the release notes');
          assert.equal(hub.tasks.length, 0);
          hub.given(g => void (g.coordinator = 'agent:studio/acme/coordinator'));
          await soon(page, page.getByText('No coordinator is up.').waitFor({state: 'detached'}));
          await sendTask(page).click();
          await dialog(page).waitFor({state: 'detached'});
        },
        {width},
      ));
  }

  for (const width of [390, 1280]) {
    test(`#1971: a sent task is cleared at once and stays gone, at ${width} px`, () =>
      open(
        async (page, hub) => {
          hub.given(g => void g.sent.push({id: 't1', press: 'p1', text: 'Fix the cart', since: new Date().toISOString(), state: 'read', outcome: 'unlinked', agents: []}));
          const clear = page.getByRole('button', {name: 'Clear from the list, the task goes on: Fix the cart'});
          await soon(page, clear.waitFor());
          const box = (await clear.boundingBox())!;
          if (width < 600) assert.ok(box.height >= 44 && box.width >= 44, `a finger's button: ${box.width}x${box.height}`);
          assert.ok(box.x + box.width <= width);
          await clear.click();
          await page.locator('[data-given]').waitFor({state: 'detached'});
          await page.reload();
          await page.locator('[data-card], a[href^="#inbox/"]').first().waitFor();
          assert.equal(await page.locator('[data-given]').count(), 0);
        },
        {width},
      ));

    test(`#1971: a double click clears one task, and the keyboard keeps its place, at ${width} px`, () =>
      open(
        async (page, hub) => {
          const task = (n: number) => ({id: `t${n}`, press: `p${n}`, text: `Task ${n}`, since: new Date().toISOString(), state: 'read' as const, outcome: 'unlinked' as const, agents: []});
          hub.given(g => void g.sent.push(task(1), task(2), task(3)));
          const clear = (n: number) => page.getByRole('button', {name: `Clear from the list, the task goes on: Task ${n}`});
          await soon(page, clear(3).waitFor());
          await clear(1).dblclick();
          await clear(1).waitFor({state: 'detached'});
          await polled(page);
          assert.deepEqual([await clear(2).count(), await clear(3).count()], [1, 1]);
          // The next line's button, and with none below, the one above.
          await settle(page);
          hub.given(g => void g.sent.push(task(4)));
          await soon(page, clear(4).waitFor());
          await clear(3).focus();
          await page.keyboard.press('Enter');
          await clear(3).waitFor({state: 'detached'});
          assert.ok(await clear(4).evaluate(b => b === document.activeElement), 'the next one');
          await settle(page);
          await page.keyboard.press('Enter');
          await clear(4).waitFor({state: 'detached'});
          assert.ok(await clear(2).evaluate(b => b === document.activeElement), 'the one before');
        },
        {width},
      ));

    test(`#2192: one list from both doors, what hides behind 'more', and 'This was not me' at ${width} px`, () =>
      open(
        async (page, hub) => {
          const ago = (min: number) => new Date(Date.now() - min * 60_000).toISOString();
          const chat = (id: string, min: number, outcome: 'working' | 'failed') => ({id, words: `chat task ${id}`, repo: 'acme/shop', since: ago(min), state: 'read' as const, outcome, report: null, agents: []});
          hub.given(g => {
            g.sent.push({id: 't1', press: 'p1', text: 'board task', since: ago(2), state: 'read', outcome: 'working', agents: []});
            g.chats = {tasks: [chat('a', 1, 'working'), chat('b', 3, 'working'), chat('c', 4, 'failed')], answered: [{ask: 'x', question: 'Blue or green?', answer: 'green', chat: 'abc', again: false}]};
          });
          const rows = page.locator('[data-given]');
          await soon(page, rows.first().waitFor());
          const words = async () => (await rows.allTextContents()).map(t => /chat task .|board task/.exec(t)![0]);
          assert.deepEqual(await words(), ['chat task a', 'board task', 'chat task b'], 'newest first');
          await page.getByRole('button', {name: '1 more, 1 failed'}).click();
          assert.equal((await words()).length, 4);
          await page.getByText('Answered from a chat: green.').waitFor();
          await page.getByRole('button', {name: 'This was not me'}).click();
          await soon(page, page.waitForFunction(() => !document.body.textContent!.includes('This was not me')));
          assert.deepEqual(hub.retaken, ['x']);
          assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
        },
        {width},
      ));

    test(`#2192: 'Sent to the coordinator' is last on the Inbox, with a question and with none, at ${width} px`, () =>
      open(
        async (page, hub) => {
          hub.given(g => {
            g.sent.push({id: 't1', press: 'p1', text: 'board task', since: new Date().toISOString(), state: 'read', outcome: 'working', agents: []});
            g.chats = {tasks: [], answered: [{ask: 'x', question: 'Blue or green?', answer: 'green', chat: 'abc', again: false}]};
          });
          const heading = page.getByRole('heading', {name: 'Sent to the coordinator'});
          // Whether nothing the Inbox shows comes after the list, in the page's order and on screen.
          const isLast = () =>
            page.evaluate(() => {
              const rows = [...document.querySelectorAll('[data-given]')];
              const before = [...document.querySelectorAll('[data-card], a[href^="#inbox/"], h1, h2, h3, h4, h5')].filter(e => e.textContent !== 'Sent to the coordinator');
              return rows.length > 0 && before.length > 0 && before.every(e => Boolean(e.compareDocumentPosition(rows[0]) & Node.DOCUMENT_POSITION_FOLLOWING) && e.getBoundingClientRect().top < rows[0].getBoundingClientRect().top);
            });
          await soon(page, heading.waitFor());
          await soon(page, page.getByText('Answered from a chat: green.').waitFor());
          assert.ok(await page.locator('[data-card], a[href^="#inbox/"]').count(), 'a question waits');
          assert.ok(await isLast(), 'with a question');
          hub.change(() => []);
          await soon(page, page.waitForFunction(() => !document.querySelector('[data-card], a[href^="#inbox/"]')));
          assert.ok(await isLast(), 'with none');
        },
        {width},
      ));

    test(`#2192: a send from the page's own field says where the task went, at ${width} px`, () =>
      open(
        async (page, hub) => {
          hub.change(() => []);
          await soon(page, field(page).waitFor());
          await field(page).fill('tidy the release notes');
          await sendTask(page).click();
          await page.getByText('Sent to the coordinator. You find it at the bottom of the Inbox.').first().waitFor();
          await soon(page, page.locator('[data-given]').getByText('tidy the release notes').waitFor());
          assert.equal(await page.evaluate(() => scrollY), 0, 'the page does not jump');
        },
        {width},
      ));

    test(`#2192: a send that did not go through stays at the field, not in the list, at ${width} px`, () =>
      open(
        async (page, hub) => {
          hub.change(() => []);
          await soon(page, field(page).waitFor());
          hub.unreachable = true;
          await field(page).fill('tidy the release notes');
          await sendTask(page).click();
          const why = page.getByText('Not sent: The hub is unreachable.');
          await why.waitFor();
          assert.equal(await field(page).inputValue(), 'tidy the release notes');
          assert.ok((await why.boundingBox())!.y > (await field(page).boundingBox())!.y);
          assert.equal(await page.locator('[data-given]').count(), 0);
          hub.unreachable = false;
          await sendTask(page).click();
          await soon(page, page.locator('[data-given]').getByText('tidy the release notes').waitFor());
          assert.equal(await why.count(), 0);
        },
        {width},
      ));

    test(`#2536: a task the board lists before the hub's reply is here stands once, at ${width} px`, () =>
      open(
        async (page, hub) => {
          hub.change(() => []);
          await soon(page, field(page).waitFor());
          const release = hub.holdReply();
          await field(page).fill('tidy the release notes');
          await sendTask(page).click();
          const rows = page.locator('[data-given]').filter({hasText: 'tidy the release notes'});
          // The hub's own row, by its id: the page's has none of the hub's.
          await soon(page, page.locator('[data-line="t1"]').waitFor());
          assert.equal(await rows.count(), 1);
          release();
        },
        {width},
      ));

    test(`#2192: a refused 'This was not me' says so on its row, at ${width} px`, () =>
      open(
        async (page, hub) => {
          hub.refuseRetake();
          hub.given(g => void (g.chats = {tasks: [], answered: [{ask: 'x', question: 'Blue or green?', answer: 'green', chat: 'abc', again: false}]}));
          const press = page.getByRole('button', {name: 'This was not me'});
          await soon(page, press.waitFor());
          await press.click();
          await page.getByText('Not taken back: neither the asker, its lead nor a coordinator is up to ask again').waitFor();
          assert.equal(await press.isDisabled(), false, 'it can be pressed again');
          assert.deepEqual(hub.retaken, []);
          assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
        },
        {width},
      ));

    test(`#1535: under a sent task its agents stand as a tree, each with its machine and state, at ${width} px`, () =>
      open(
        async (page, hub) => {
          const started = (id: string, by: string, state: string | null, ...tasks: string[]) => ({id: `agent:studio/acme/${id}`, by: `agent:studio/acme/${by}`, host: 'studio', state, tasks: tasks.map(state => ({id: 'task:acme/shop#1', title: 'Cart', state}))});
          hub.given(g => void g.sent.push({id: 't1', press: 'p1', text: 'Fix the cart', since: new Date().toISOString(), state: 'read', outcome: 'working', agents: [started('export', 'cart-lead', 'working', 'working'), started('cart-lead', 'coordinator', 'idle')]}));
          const rows = page.locator('[data-started]');
          // The row names the last agent of the tree; '+1' opens the others (#2192).
          await soon(page, page.locator('[data-given]').getByRole('link', {name: 'export'}).waitFor());
          assert.equal(await rows.count(), 0);
          await page.locator('[data-given]').getByRole('link', {name: '+1'}).click();
          await rows.first().waitFor();
          assert.deepEqual(await rows.evaluateAll(all => all.map(r => r.getAttribute('data-started')!.split('/').pop())), ['cart-lead', 'export']);
          await rows.nth(1).getByText('studio · working').waitFor();
          const name = async (i: number) => (await rows.nth(i).getByRole('link').boundingBox())!.x;
          assert.ok((await name(1)) > (await name(0)), 'under the lead');
          await page.locator('[data-given]').getByText(/^working ·/).waitFor();
          assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
          hub.given(g => {
            g.sent[0].outcome = 'done';
            g.sent[0].agents![0] = started('export', 'cart-lead', null, 'completed');
          });
          await soon(page, page.locator('[data-given]').getByText(/^done ·/).waitFor());
          // #1902: the coordinator's words on a task that needed no work, as plain text.
          hub.given(g => void Object.assign(g.sent[0], {outcome: 'answered', answer: 'Already `there`.'}));
          await soon(page, page.locator('[data-given]').getByText('Already `there`.').waitFor());
          assert.equal(await page.locator('[data-given]').getByText(/^answered ·/).count(), 1);
          assert.equal(await rows.nth(1).getByRole('link').count(), 0, 'one that is not up leads nowhere');
          await rows.nth(0).getByRole('link', {name: 'cart-lead'}).click();
          await page.getByRole('heading', {level: 1, name: 'Agents'}).waitFor();
          await page.locator('[data-marked]').getByText('cart-lead').waitFor();
        },
        {width, state: {agents: Object.fromEntries(['export', 'cart-lead'].map(name => [`agent:studio/acme/${name}`, {host: 'studio', state: 'idle', since: new Date().toISOString()}]))}},
      ));
  }

  test('#1496: a failed send keeps the text over a reload, and the retry is the same press', () =>
    open(async (page, hub) => {
      hub.unreachable = true;
      await startNew(page);
      await field(page).fill('fix the flaky test');
      await sendTask(page).click();
      await dialog(page).getByText('Not sent: The hub is unreachable.').waitFor();
      await page.reload();
      // The Inbox says so with the dialog closed.
      await page.getByText('Not sent: The hub is unreachable.').waitFor();
      await startNew(page);
      assert.equal(await field(page).inputValue(), 'fix the flaky test');
      hub.unreachable = false;
      await sendTask(page).click();
      await dialog(page).waitFor({state: 'detached'});
      assert.equal(await page.getByText(/Not sent/).count(), 0);
      await startNew(page);
      assert.equal(await field(page).inputValue(), '');
    }));

  test('#1496: a task the hub took but whose reply was lost clears itself once the board lists it, away from the Inbox', () =>
    open(async (page, hub) => {
      await page.goto(`${hub.url}#tree`);
      hub.replyLost = true;
      await startNew(page);
      await field(page).fill('update the changelog');
      await sendTask(page).click();
      // The board lists it: the press is settled, the window goes, and nothing is left to retry.
      await soon(page, dialog(page).waitFor({state: 'detached'}));
      await startNew(page);
      assert.equal(await field(page).inputValue(), '');
      assert.equal(await page.getByText(/Not sent/).count(), 0);
      assert.equal(new Set(hub.tasks.map(t => t.press)).size, 1);
    }));

  test('#1496: a click on an answer while the empty field has the focus answers what was clicked', () =>
    open(
      async (page, hub) => {
        const items = ['first', 'second', 'third'].map(id => hub.item(id)!);
        hub.change(() => []);
        await soon(page, field(page).waitFor());
        await field(page).click();
        // The questions arrive under a field that has the focus: it stays until the focus leaves.
        hub.change(() => items);
        const target = option(page, 'first', 'Monthly first');
        await soon(page, target.waitFor());
        await target.click();
        await card(page, 'first').getByRole('button', {name: 'Undo'}).waitFor();
        assert.deepEqual(hub.posts.map(p => p.answer), ['Monthly first — keep it as it is today']);
        await field(page).waitFor({state: 'detached'});
      },
      // Tall, so nothing scrolls: scroll anchoring would hide a moving card.
      {width: 1440, height: 2400},
    ));


  for (const width of [390, 1280]) {
    test(`a card's links read short, its list stands under its marks, nothing over the edge at ${width} px (#1498)`, () =>
      open(
        async (page, hub) => {
          hub.change(() => void Object.assign(hub.item('first')!.ask, WALL));
          // A phone reads it on the question's own screen (#1504).
          if (width < 768) await page.locator('a[href="#inbox/first"]').click();
          // The pointer stays where the row was, maybe on a link: its tooltip would read as text.
          await page.mouse.move(0, 0);
          const first = card(page, 'first');
          const link = (name: string) => first.getByRole('link', {name: new RegExp(`^${name} ?\\(opens`)});
          // One repository on the card: its number is enough.
          await soon(page, link('#102').waitFor());
          assert.equal(await link('#102').getAttribute('href'), 'https://github.com/acme/storefront-and-checkout/pull/102');
          assert.equal(await link('acme/storefront-and-checkout#101').getAttribute('href'), 'https://github.com/acme/storefront-and-checkout/issues/101');
          assert.equal(await link('Build log').count(), 1);
          // A link out of the board is underlined, in the text, the head and the options (#3277).
          const lines = await (width < 768 ? page.locator('body') : first).locator('a[target="_blank"]').evaluateAll(all => all.map(a => getComputedStyle(a).textDecorationLine));
          assert.ok(lines.length >= 4);
          assert.deepEqual([...new Set(lines)], ['underline']);
          assert.equal(await link('#101').getAttribute('href'), 'https://github.com/acme/storefront-and-checkout/pull/101');
          await page.getByRole('tooltip').waitFor({state: 'hidden'});
          assert.doesNotMatch(await first.innerText(), /https:/);
          await link('#102').hover();
          await page.getByRole('tooltip').getByText('https://github.com/acme/storefront-and-checkout/pull/102').waitFor();
          const marks = await first.getByText('-', {exact: true}).evaluateAll(all => all.map(mark => mark.getBoundingClientRect().x));
          assert.equal(marks.length, 3);
          assert.equal(new Set(marks).size, 1);
          assert.ok(await first.evaluate(c => c.scrollWidth <= c.clientWidth && c.getBoundingClientRect().right <= innerWidth));
          // A second repository: each number says which.
          hub.change(() => void (hub.item('first')!.ask.context += '\nThe other side is acme/data#7.'));
          await soon(page, link('acme/storefront-and-checkout#102').waitFor());
        },
        {width},
      ));
  }
});

for (const width of [1200, 390]) {
  test(`a card says which goal it is for and leads its rule to the project's Rules, at ${width} px (#2881)`, () =>
    open(
      async (page, hub) => {
        hub.change(items => {
          items[0].goal = {id: 'goal:pay', text: 'A customer can pay on one page'};
          items[0].rules = 'storefront';
          items[0].ask.rule = 'product choice';
          items[0].ask.why = 'It changes what visitors see.';
        });
        if (width < 600) await page.goto(`${hub.url}#inbox/first`);
        const scope = width < 600 ? page.locator('body') : card(page, 'first');
        await scope.getByRole('link', {name: 'A customer can pay on one page'}).waitFor({timeout: 10_000});
        assert.equal(await scope.getByRole('link', {name: 'A customer can pay on one page'}).getAttribute('href'), '#goals/goal:pay');
        assert.equal(await scope.getByRole('link', {name: 'product choice'}).getAttribute('href'), '#rules/storefront');
        assert.equal(await page.getByRole('link', {name: 'Open pane'}).count(), 0);
      },
      {width},
    ));
}

// A refusal is said where the press was, and its card keeps the mark (#2881).
for (const [how, press] of [
  ['an option', async (page: Page) => option(page, 'first', 'Yearly first').click()],
  ['own words', async (page: Page) => (await card(page, 'first').getByRole('textbox').fill('my words'), card(page, 'first').getByRole('button', {name: 'Send my words'}).click())],
  ['the send back', async (page: Page) => card(page, 'first').getByRole('button', {name: /^Send it back/}).click()],
] as const) {
  test(`a refused press of ${how} is shown at the foot of its card, which stays marked (#2881)`, () =>
    open(async (page, hub) => {
      hub.change(items => {
        items[0].send_back = 'agent:studio/acme/coordinator';
      });
      await page.route('**/board/answer', route => route.fulfill({status: 409, json: {error: 'ask:1 is already answered ("b"); an implementer\'s ask takes one answer'}}));
      await card(page, 'first').getByRole('button', {name: /^Send it back/}).waitFor({timeout: 10_000});
      await settle(page);
      await press(page);
      const refused = card(page, 'first').getByText('Not sent: this question was answered already.');
      await refused.waitFor({timeout: 10_000});
      // What was pressed, not the words the asker would get.
      if (how === 'the send back') await card(page, 'first').getByText('Your choice was “Send it back”').waitFor({timeout: 10_000});
      await page.waitForFunction(() => (document.activeElement as HTMLElement | null)?.dataset.card === 'first');
      const box = (await refused.boundingBox())!;
      assert.ok(box.y >= 0 && box.y + box.height <= page.viewportSize()!.height, `in sight, at ${box.y}`);
      assert.equal(await page.getByRole('button', {name: 'Try again'}).count(), 0, 'the same press cannot succeed');
      await card(page, 'first').getByRole('button', {name: 'Show the answer'}).click();
      await refused.waitFor({state: 'detached'});
    }));
}

test('any other refusal is said in the hub’s words (#2881)', () =>
  open(async page => {
    await page.route('**/board/answer', route => route.fulfill({status: 409, json: {error: 'ask:1 is passed on; answer the card ask:2'}}));
    await settle(page);
    await option(page, 'first', 'Yearly first').click();
    await card(page, 'first').getByText('Not saved: ask:1 is passed on; answer the card ask:2').waitFor({timeout: 10_000});
    assert.equal(await page.getByRole('button', {name: 'Try again'}).count(), 0);
  }));

suite('send it back (#2881)', {concurrency: availableParallelism()}, () => {
  const BACK = 'Send it back: pricing-lead decides';
  for (const width of [1200, 390]) {
    test(`answers “Decide this yourself” as no approval, with Undo; other answers mark nothing, at ${width} px`, () =>
      open(
        async (page, hub) => {
          hub.change(items => {
            items[0].send_back = 'agent:studio/acme/pricing-lead';
          });
          const show = async (id: string) => {
            if (width < 600) await page.goto(`${hub.url}#inbox/${id}`);
          };
          const scope = (id: string) => (width < 600 ? page.locator('body') : card(page, id));
          await show('first');
          await scope('first').getByRole('button', {name: BACK}).waitFor();
          assert.equal(await page.getByText('Not sent yet').count(), 0, 'nothing typed, nothing to warn of');
          await scope('first').getByRole('textbox').fill('half a thought');
          await scope('first').getByText('Not sent yet').waitFor();
          await scope('first').getByRole('textbox').fill('');
          assert.equal(await page.getByRole('checkbox').count(), 0, 'no tick anywhere');
          await settle(page);
          await scope('first').getByRole('button', {name: BACK}).click();
          await arrived(hub.posts, 1);
          await page.getByText('Sent back. pricing-lead decides.').first().waitFor();
          await settle(page);
          await page.getByRole('button', {name: 'Undo'}).first().click();
          // A phone went back to the list with the press.
          await show('first');
          await scope('first').getByRole('button', {name: BACK}).waitFor();
          await settle(page);
          await scope('first').getByRole('button', {name: /Yearly first/}).click();
          await arrived(hub.posts, 3);
          const answers = hub.posts.filter(p => p.answer);
          assert.deepEqual(answers.map(p => [p.answer, p.approve, p.avoidable]), [['Decide this yourself', false, true], ['Yearly first — the saving is shown next to the price', false, undefined]]);
          // Where the hub does not offer it, there is no button.
          await show('second');
          await scope('second').getByRole('button', {name: /./}).first().waitFor();
          assert.equal(await scope('second').getByRole('button', {name: BACK}).count(), 0);
        },
        {width},
      ));
  }
});

// #2881: a finding only the person can handle is one line above the questions, and not counted.
for (const width of [1200, 390]) {
  test(`the fleet’s own alarm is one line above the questions, with the way to it, at ${width} px`, () =>
    open(
      async (page, hub) => {
        hub.finds([{kind: 'bug', subject: 'host:studio', detail: 'a caught error'}]);
        await page.clock.runFor(11_000);
        const line = page.getByText('agent-fleet found a bug in itself.');
        await line.waitFor();
        const first = page.locator('[data-card], a[href="#inbox/first"]').first();
        const at = (await line.boundingBox())!;
        assert.ok(at.y < (await first.boundingBox())!.y, 'above the questions');
        assert.ok(at.height < 60, `one line or two: ${at.height}`);
        assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
        assert.ok((await page.title()).startsWith('(3) '), 'the red number counts questions only');
        await page.getByRole('link', {name: 'Open', exact: true}).click();
        await page.getByRole('heading', {level: 1, name: 'Findings'}).waitFor();
        assert.equal(await line.count(), 0, 'the Findings tab shows each itself');
      },
      {width},
    ));
}
