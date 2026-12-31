// The Inbox on a phone (#1504): the list, and one question a screen. Invented data.
import assert from 'node:assert/strict';
import {availableParallelism} from 'node:os';
import {after, before, suite, test} from 'node:test';
import {type Browser, type Locator, type Page} from 'playwright';
import {polled, soon} from './clock.ts';
import {LEAD, arrived, fakeHub} from './fakeHub.ts';
import {engine, isWebKit} from './engine.ts';
import {still} from './still.ts';

let browser: Browser;
before(async () => {
  browser = await engine.launch();
});
after(() => browser.close());

type Hub = Awaited<ReturnType<typeof fakeHub>>;

const since = new Date(Date.now() - 5 * 60_000).toISOString();
const agent = (state: string) => ({state, since, host: 'studio'});
/** Five at work, one stuck, one the fleet pauses itself. */
const FLEET = {
  agents: Object.fromEntries([...['a', 'b', 'c', 'd', 'e'].map(n => [`agent:studio/acme/${n}`, agent('working')]), ['agent:studio/acme/search-index', agent('blocked')], ['agent:studio/acme/paused', agent('idle')]]),
  episodes: {'agent:studio/acme/search-index': {cause: 'silent', detail: 'nothing for 50 minutes', since}, 'agent:studio/acme/paused': {cause: 'waiting', since}},
};

async function open(run: (page: Page, hub: Hub) => Promise<void>, {hash = '#inbox', height = 844, holdMs = 10_000} = {}) {
  const hub = await fakeHub(holdMs, FLEET);
  const context = await browser.newContext({viewport: {width: 390, height}, hasTouch: true, isMobile: true});
  const problems: string[] = [];
  context.on('weberror', error => {
    // How WebKit reports a request that a reload cut off.
    if (isWebKit && /due to access control checks\.$/.test(error.error().message)) return;
    problems.push(error.error().message);
  });
  context.on('console', said => {
    if (/Content Security Policy/.test(said.text())) problems.push(said.text());
  });
  try {
    const page = await context.newPage();
    await page.clock.install();
    await page.goto(`${hub.url}#token=good`);
    await row(page, 'first').waitFor();
    if (hash !== '#inbox') await page.goto(hub.url + hash);
    await run(page, hub);
    assert.deepEqual(problems, []);
  } finally {
    await context.close();
    hub.close();
  }
}

const row = (page: Page, id: string) => page.locator(`a[href="#inbox/${id}"]`);
const screen = (page: Page) => page.locator('[data-question]');
/** The list's line about an answer. */
const said = (page: Page, id: string) => page.locator(`[data-card="${id}"]:not([data-question])`).first();
/** Waits out the half second in which no answer is taken after the screen opened. */
const settle = (page: Page) => page.clock.runFor(600);
const openRow = async (page: Page, id: string) => {
  await row(page, id).click();
  await screen(page).waitFor();
  await settle(page);
};
const button = (page: Page, name: RegExp | string) => screen(page).getByRole('button', {name});
const box = async (l: Locator) => (await still(l.page()), (await l.boundingBox())!);
const onScreen = async (page: Page, l: Locator) => {
  const b = await box(l);
  assert.ok(b.y >= 0 && b.y + b.height <= page.viewportSize()!.height, `at ${b.y}, ${b.height} high`);
};
const noOverflow = async (page: Page) => assert.equal(await page.evaluate(() => [...document.querySelectorAll('body *')].filter(n => !n.closest('dialog, [popover]') && n.getBoundingClientRect().width > 1 && n.getBoundingClientRect().right > innerWidth + 1).length), 0);

// Side by side: each test has its own hub and browser context.
suite('the Inbox on a phone', {concurrency: availableParallelism()}, () => {
  test('#3114: the question screen keeps a change being typed when the hub lists the card no longer', () =>
    open(async (page, hub) => {
      hub.change(items => void (items[0].answer = {answer: 'Monthly first — keep it as it is today', acked: null}));
      await polled(page);
      await page.goto(`${hub.url}#inbox/first`);
      await button(page, 'Change').click();
      await screen(page).getByRole('textbox').fill('yearly, but say the monthly price too');
      hub.change(items => items.filter(item => item.id !== 'first'));
      await polled(page);
      assert.equal(await screen(page).getByRole('textbox').inputValue(), 'yearly, but say the monthly price too');
    }));

  test('the list: Start new and no field, what needs you, three at work and the rest behind a link, then the stuck', () =>
    open(async page => {
      for (const name of ['Needs you 3', 'Working 5', 'Stuck 1']) await page.getByRole('heading', {name}).waitFor();
      assert.equal(await page.locator('[data-give-task]').count(), 0);
      assert.ok((await box(page.getByRole('button', {name: 'Start new'}))).height >= 44);
      assert.match((await row(page, 'first').locator('xpath=ancestor::li').innerText()), /Blocks work · pricing-page-and-plan-comparison-lead · /);
      assert.equal(await page.locator('a[href="#agents"]').count(), 3 + 1 + 1, 'three working, "2 more", the stuck one');
      await page.getByRole('link', {name: '2 more'}).waitFor();
      await page.getByText('silent: nothing for 50 minutes').waitFor();
      // Working, needs you and stuck each have their shape (#1465), and each is said in a word.
      for (const [shape, word] of [['working', 'working'], ['asking', 'needs you'], ['stuck', 'stuck']]) assert.equal(await page.locator(`[data-mark="${shape}"]`).first().getAttribute('aria-label'), word);
      assert.equal(await page.locator('[data-card]').count(), 0);
      await page.getByRole('button', {name: 'Start new'}).click();
      assert.equal(await page.locator('[data-give-task] kbd').count(), 0, 'no Ctrl key on Send');
      await page.keyboard.press('Escape');
      await noOverflow(page);
    }));

  test('a row opens its question at its own address; Back returns, and a reload stays', () =>
    open(async page => {
      await openRow(page, 'first');
      assert.equal(new URL(page.url()).hash, '#inbox/first');
      assert.equal(await page.getByRole('navigation', {name: 'Views'}).count(), 0, 'no bar under a question');
      await screen(page).getByRole('heading', {name: 'Which plan should the pricing page show first?'}).waitFor();
      await screen(page).getByText('Both versions are built.', {exact: false}).waitFor();
      await screen(page).getByRole('img', {name: /pricing-pages/}).waitFor();
      assert.equal(await screen(page).getByRole('link', {name: /#88/}).getAttribute('href'), 'https://github.com/acme/storefront-and-checkout/issues/88');
      await screen(page).getByText('Blocks work', {exact: true}).waitFor();
      // The recommended option says so, each row is a finger high, all on the screen.
      await button(page, /^Yearly first\s*, recommended/).waitFor();
      const options = await screen(page).getByRole('listitem').filter({hasText: /first|Something/}).all();
      assert.equal(options.length, 3);
      for (const o of options) {
        assert.ok((await box(o)).height >= 44);
        await onScreen(page, o);
      }
      for (const name of ['Inbox', 'Send my words']) assert.ok((await box(button(page, name))).height >= 44, name);
      await noOverflow(page);
      await page.reload();
      await screen(page).waitFor();
      await button(page, 'Inbox').click();
      await row(page, 'first').waitFor();
      assert.equal(new URL(page.url()).hash, '#inbox');
    }));

  test('the worktrees from before the fleet: three by name, and "and N more" opens every path (#2968)', () =>
    open(async (page, hub) => {
      const names = ['login', 'cart', 'search', 'invoices', 'emails'];
      hub.change(items => {
        items[0].ask.cause = 'ownerless@studio/before-fleet';
        items[0].ask.context = `Their commits are pushed.\n\n${names.map(n => `- ${n}: /code/worktrees/${n}`).join('\n')}`;
      });
      const shown = screen(page);
      const more = shown.getByRole('button', {name: 'and 2 more'});
      await soon(page, more.waitFor());
      assert.equal(await shown.getByText('search', {exact: true}).count(), 1);
      assert.equal(await shown.getByText('/code/worktrees/', {exact: false}).filter({visible: true}).count(), 0);
      await more.click();
      await soon(page, shown.getByRole('button', {name: 'all 5'}).waitFor());
      for (const n of names) await soon(page, shown.getByText(`/code/worktrees/${n}`, {exact: true}).waitFor());
    }, {hash: '#inbox/first'}));

  test('after an answer the list is back, saying what was chosen, with Undo', () =>
    open(async (page, hub) => {
      await openRow(page, 'first');
      await button(page, /^Yearly first/).click();
      await page.getByRole('heading', {name: 'Needs you 2'}).waitFor();
      assert.equal(new URL(page.url()).hash, '#inbox');
      const line = said(page, 'first');
      await line.getByText('You chose “Yearly first — the saving is shown next to the price”.', {exact: false}).waitFor();
      assert.ok((await box(line)).y < (await box(row(page, 'second'))).y);
      assert.ok((await box(line.getByRole('button', {name: 'Undo'}))).height >= 44);
      await line.getByRole('button', {name: 'Undo'}).click();
      await row(page, 'first').waitFor();
      assert.equal(hub.posts.length, 1);
      // The system's Back does not return to the answered screen.
      await page.goBack();
      assert.equal(await screen(page).count(), 0);
    }));

  test('once sent the list still says it, and Change opens the question again', () =>
    open(
      async (page, hub) => {
        await openRow(page, 'second');
        await button(page, /^Yes, delete them/).click();
        const line = said(page, 'second');
        await soon(page, line.getByRole('button', {name: 'Change', exact: true}).click());
        await screen(page).getByText('Changing your answer', {exact: false}).waitFor();
        assert.match(await button(page, /^Yes, delete/).innerText(), /current/);
        await settle(page);
        await button(page, /^Keep them/).click();
        await line.waitFor();
        await polled(page);
        await arrived(hub.posts, 2);
        assert.equal(hub.posts[1].replaces, 'Yes, delete them — the archive copy stays');
      },
      {holdMs: 100},
    ));

  test('an option that needs a note asks for it; a note kept over a reload', () =>
    open(async (page, hub) => {
      await openRow(page, 'first');
      await button(page, /^Something else/).click();
      const note = screen(page).getByLabel('What should change?');
      await note.fill('show both side by side');
      assert.equal(hub.posts.length, 0);
      await page.reload();
      await screen(page).waitFor();
      assert.equal(await note.inputValue(), 'show both side by side');
      assert.equal(await screen(page).locator('kbd').count(), 0);
      await settle(page);
      await button(page, 'Send with this note').click();
      await said(page, 'first').getByRole('button', {name: 'Undo'}).waitFor();
      assert.equal(hub.posts[0].answer, 'Something else — say what to change — show both side by side');
    }));

  test('an answer of one’s own', () =>
    open(async (page, hub) => {
      await openRow(page, 'third');
      await screen(page).getByRole('textbox').fill('publish on Tuesday');
      await button(page, 'Send my words').click();
      await said(page, 'third').waitFor();
      assert.equal(await button(page, /Approv/).count(), 0);
      await arrived(hub.posts, 1);
      assert.deepEqual(hub.posts.map(p => [p.answer, p.approve]), [['publish on Tuesday', false]]);
    }));

  test('the keys of a card: a digit chooses the option of that number', () =>
    open(async (page, hub) => {
      await openRow(page, 'first');
      await page.keyboard.press('2');
      await said(page, 'first').waitFor();
      await arrived(hub.posts, 1);
      assert.equal(hub.posts[0].answer, 'Monthly first — keep it as it is today');
    }));

  test('a failed send says so on the list and retries as itself, over a reload', () =>
    open(async (page, hub) => {
      await openRow(page, 'first');
      hub.unreachable = true;
      await button(page, /^Yearly first/).click();
      await page.getByText('Not saved: The hub is unreachable.').waitFor();
      await page.reload();
      await page.getByText('Not saved:', {exact: false}).waitFor();
      hub.unreachable = false;
      await page.getByRole('button', {name: 'Try again'}).click();
      await said(page, 'first').getByRole('button', {name: 'Undo'}).waitFor();
      assert.equal(hub.posts.at(-1)!.answer, 'Yearly first — the saving is shown next to the price');
    }));

  test('many long options scroll below the question; the question stays on the screen', () =>
    open(
      async (page, hub) => {
        hub.change(items => {
          items[0].ask.options = Array.from({length: 9}, (_, i) => `Plan ${i + 1} — ${'a long detail of what it does. '.repeat(4)}`);
        });
        await openRow(page, 'first');
        await onScreen(page, screen(page).getByRole('heading').first());
        const last = button(page, /^Plan 9/);
        await last.scrollIntoViewIfNeeded();
        await onScreen(page, last);
        await onScreen(page, screen(page).getByRole('heading').first());
        await noOverflow(page);
      },
      {height: 667},
    ));

  test('a long question is read in full, and a gone asker is said', () =>
    open(async (page, hub) => {
      hub.change(items => {
        items[2].ask = {...items[2].ask, question: `${'The import job keeps every old file. '.repeat(30)}Keep them?`, task: 'task:acme/shop#9'};
        items[2].gone = {to: LEAD, finished: true};
      });
      await soon(page, page.getByRole('heading', {name: 'The agent that asked is gone 1'}).waitFor());
      await openRow(page, 'third');
      await screen(page).getByRole('heading', {name: 'acme/shop#9'}).waitFor();
      await screen(page).getByText('Keep them?', {exact: true}).waitFor();
      await screen(page).getByText('gets your answer', {exact: false}).waitFor();
      await onScreen(page, button(page, /^Publish/));
    }));

  test('an address of no question shows the list', () =>
    open(
      async page => {
        await row(page, 'first').waitFor();
        assert.equal(await screen(page).count(), 0);
      },
      {hash: '#inbox/nothing'},
    ));

  test('a tap on a row while the empty task field has the focus opens that row', () =>
    open(async (page, hub) => {
      const items = ['first', 'second', 'third'].map(id => hub.item(id)!);
      hub.change(() => []);
      const field = page.getByRole('textbox', {name: 'What should the fleet do?'});
      await soon(page, field.waitFor());
      await field.click();
      hub.change(() => items);
      await soon(page, row(page, 'second').waitFor());
      await row(page, 'second').click();
      await screen(page).getByRole('heading', {name: 'Delete the 2024 import files?'}).waitFor();
    }));

  // Playwright has no on-screen keyboard: what iOS tells the page about one is told by hand (#1659).
  const KEYBOARD_UP = 420;
  const keyboard = (page: Page, height: number, top = 0) =>
    page.evaluate(
      ([height, top]) => {
        const view = window.visualViewport!;
        Object.defineProperty(view, 'height', {configurable: true, get: () => height});
        Object.defineProperty(view, 'offsetTop', {configurable: true, get: () => top});
        view.dispatchEvent(new Event('resize'));
      },
      [height, top],
    );
  /**
   * `l` is whole inside what is seen, and nothing lies over it or cuts it off. Waited for: the page
   * scrolls to it a frame or more after it is told (#1706).
   */
  const inSight = async (l: Locator, height: number, top = 0) => {
    const look = () => l.evaluate((node, [top, height]) => {
      const r = node.getBoundingClientRect();
      if (r.top < top || r.bottom > top + height) return `at ${r.top}, ${r.height} high, seen ${top} to ${top + height}`;
      return [r.top + 2, r.bottom - 2].every(y => node.contains(document.elementFromPoint(r.left + r.width / 2, y))) ? '' : 'covered';
    }, [top, height]);
    let wrong = await look();
    for (const until = Date.now() + 5000; wrong && Date.now() < until; wrong = await look()) await l.page().waitForTimeout(50);
    assert.equal(wrong, '');
  };
  const lines = (n: number) => Array.from({length: n}, (_, i) => `Step ${i + 1} of the plan`).join('\n');

  for (const down of [false, true]) {
    test(`Start new with the keyboard up: Send is seen with 1, 12 and 40 lines${down ? ', and with no coordinator up' : ''}`, () =>
      open(async (page, hub) => {
        if (down) {
          hub.given(g => void (g.coordinator = null));
          await polled(page);
        }
        await page.getByRole('button', {name: 'Start new'}).click();
        const dialog = page.getByRole('dialog');
        const send = dialog.getByRole('button', {name: 'Send'});
        const field = dialog.getByRole('textbox');
        await field.waitFor();
        for (const top of [0, 60]) {
          await keyboard(page, KEYBOARD_UP, top);
          for (const n of [0, 1, 12, 40]) {
            await field.fill(n ? lines(n) : '');
            await soon(page, send.waitFor());
            await inSight(send, KEYBOARD_UP, top);
            await inSight(dialog.getByRole('button', {name: 'Close'}), KEYBOARD_UP, top);
          }
        }
        // Safari has reported 100 px more than its keyboard leaves, and stayed there: Send is above that too.
        for (const n of [0, 40]) {
          await keyboard(page, KEYBOARD_UP + 100);
          await field.fill(n ? lines(n) : '');
          await inSight(send, KEYBOARD_UP);
          await inSight(dialog.getByRole('button', {name: 'Close'}), KEYBOARD_UP);
          // The layout's height: the window's entrance scales what a box measures.
          assert.ok(await send.evaluate(node => (node as HTMLElement).offsetHeight) >= 44);
        }
        assert.equal(await send.count(), 1);
        if (down) await dialog.getByText('No coordinator is up.', {exact: false}).waitFor();
        // The keyboard is put away: the window is as it was.
        await keyboard(page, 844);
        await soon(page, send.waitFor());
        const y = async () => Math.round((await box(dialog)).y);
        for (const until = Date.now() + 5000; (await y()) !== 8 && Date.now() < until; ) await page.waitForTimeout(50);
        assert.equal(await y(), 8);
      }));
  }

  test('a question with the keyboard up: what is typed and its Send are seen', () =>
    open(async page => {
      await openRow(page, 'first');
      const field = screen(page).getByRole('textbox');
      await field.fill(lines(12));
      await field.focus();
      await keyboard(page, KEYBOARD_UP, 60);
      await inSight(screen(page).getByRole('button', {name: 'Send my words'}), KEYBOARD_UP, 60);
      await inSight(button(page, 'Inbox'), KEYBOARD_UP, 60);
      // The options are a scroll of the footer away (#1879).
      for (const name of [/^Yearly first/, /^Monthly first/, /^Something else/]) {
        await button(page, name).scrollIntoViewIfNeeded();
        await inSight(button(page, name), KEYBOARD_UP, 60);
      }
    }));

  test('a sent task with a long text keeps when it was sent on one line (#1683)', () =>
    open(async (page, hub) => {
      hub.given(g => void g.sent.push({id: 't1', press: 'p', text: 'Fix the failing tests in my-repo and then open a pull request for review', since, state: 'sent'}));
      await polled(page);
      const said = page.locator('[data-given]').getByText(/^sent · /);
      await soon(page, said.waitFor());
      assert.ok((await box(said)).height < 30, `${(await box(said)).height} px high`);
      await noOverflow(page);
    }));


  // A finger's taps are held while a window comes in: 150 ms of that, not the theme's 400 (#2090).
  // By the entrance's own duration and end, not by the clock: a loaded machine starts it late.
  test('Start new comes in within 150 ms and then takes a tap', () =>
    open(async page => {
      await page.getByRole('button', {name: 'Start new'}).tap();
      const dialog = page.getByRole('dialog');
      const seconds = await dialog.evaluate(el => parseFloat(getComputedStyle(el).animationDuration));
      assert.ok(seconds > 0 && seconds <= 0.15, `the entrance takes ${seconds} s`);
      await dialog.evaluate(el => Promise.allSettled(el.getAnimations().map(a => a.finished)).then(() => undefined));
      // The cover that holds taps goes just after; a tap on the words waits for it.
      await dialog.getByText('Build an iOS app for my recipes').tap();
      assert.equal(await dialog.getByRole('textbox').inputValue(), 'Build an iOS app for my recipes');
    }));

  test('with reduced motion Start new only fades in', () =>
    open(async page => {
      await page.emulateMedia({reducedMotion: 'reduce'});
      // The fade is made to last: it takes 150 ms, a busy machine can be later than that, and then
      // there is nothing to read (#2345). So it is still running whenever it is looked at.
      await page.addStyleTag({content: 'dialog, [role=dialog] { animation-duration: 600s !important; transition-duration: 600s !important; }'});
      await page.getByRole('button', {name: 'Start new'}).tap();
      const dialog = page.getByRole('dialog');
      await dialog.waitFor();
      const moves = await dialog.evaluate(el => el.getAnimations().flatMap(a => (a.effect as KeyframeEffect).getKeyframes().flatMap(k => Object.keys(k))));
      assert.ok(moves.includes('opacity'), `no fade: ${moves}`);
      assert.deepEqual(moves.filter(k => /transform|translate|scale|rotate/.test(k)), []);
    }));

  test('the toast after Send comes once the window has gone, and a moment later (#1683)', () =>
    open(async page => {
      await page.getByRole('button', {name: 'Start new'}).click();
      const dialog = page.getByRole('dialog');
      await dialog.getByRole('textbox').fill('tidy the release notes');
      // When the window left the page and when the toast's words came, by the page's own clock.
      await page.evaluate(() => {
        const at = ((window as unknown as {at: {gone?: number; said?: number}}).at = {} as {gone?: number; said?: number});
        new MutationObserver(() => {
          if (!document.querySelector('[role=dialog] textarea, dialog textarea')) at.gone ??= performance.now();
          if (document.body.textContent!.includes('You find it at the bottom of the Inbox.')) at.said ??= performance.now();
        }).observe(document.body, {childList: true, subtree: true, characterData: true});
      });
      await dialog.getByRole('button', {name: 'Send'}).click();
      // Not fast-forwarded: a clock that jumps 3 s at a time can bring the toast and dismiss it
      // between two looks (#2128). The installed clock runs by itself too.
      await page.getByText('You find it at the bottom of the Inbox.').first().waitFor();
      const {gone, said} = await page.evaluate(() => (window as unknown as {at: {gone: number; said: number}}).at);
      // Clearly later, not the page's whole 400 ms: the fake clock starts a timer from its last tick, up to 100 ms ago or more.
      assert.ok(said - gone >= 200, `${said - gone} ms after the window went`);
    }));

});
