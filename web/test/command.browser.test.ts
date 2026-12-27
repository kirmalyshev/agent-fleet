// A command the operator is to run (#1641): its own block on the card, and Copy. Invented data.
import assert from 'node:assert/strict';
import {after, before, suite, test} from 'node:test';
import {type Browser, type Page} from 'playwright';
import {fakeHub} from './fakeHub.ts';
import {engine, isWebKit} from './engine.ts';

let browser: Browser;
before(async () => {
  browser = await engine.launch();
});
after(() => browser.close());

const KILL = 'kill 164495 160811';
const SECOND = `git -C "/path/to/checkout" commit -m 'fix:  two  spaces'; echo <b>x</b> https://example.com/a \`id\``;
const LONG = `echo ${'x'.repeat(600)} ${'--flag '.repeat(50)}end`;

type Run = (page: Page) => Promise<void>;
/** The first card asks with `context`; `isBare` is a page the browser gives no clipboard. */
async function open(run: Run, {context = `Both are mine.\n\n$ laptop: ${KILL}\n$ laptop: ${SECOND}`, question = 'May you stop my two test processes?', width = 1440, isBare = false} = {}) {
  const hub = await fakeHub();
  hub.change(items => {
    items[0].ask = {...items[0].ask, question, context};
  });
  const phone = width < 700;
  const browsing = await browser.newContext({viewport: {width, height: 900}, hasTouch: phone, isMobile: phone});
  // WebKit knows no permission to write: a press is enough there, as in Safari.
  await browsing.grantPermissions(isWebKit ? ['clipboard-read'] : ['clipboard-read', 'clipboard-write']);
  if (isBare) await browsing.addInitScript(() => Object.defineProperty(navigator, 'clipboard', {value: undefined}));
  const problems: string[] = [];
  browsing.on('weberror', error => problems.push(error.error().message));
  try {
    const page = await browsing.newPage();
    await page.clock.install();
    await page.goto(`${hub.url}#tab=inbox&token=good`);
    await page.locator('[data-card], a[href^="#inbox/"]').first().waitFor();
    if (phone) await page.goto(`${hub.url}#inbox/first`);
    await page.locator('[data-command]').first().waitFor();
    await run(page);
    assert.deepEqual(problems, []);
  } finally {
    await browsing.close();
    hub.close();
  }
}

const card = (page: Page) => page.locator('[data-card="first"]');
const block = (page: Page, i: number) => card(page).locator('[data-command]').nth(i);
const copy = (page: Page, i: number) => block(page, i).getByRole('button', {name: /^(Copy|Copied)$/});
const clipboard = (page: Page) => page.evaluate(() => navigator.clipboard.readText());
const selected = (page: Page) => page.evaluate(() => getSelection()!.toString());

// One at a time: the pages of a browser share its clipboard.
suite('a command on a card', () => {
  test('each command has a block and a button, and Copy gives exactly the command', () =>
    open(async page => {
      assert.equal(await card(page).locator('[data-command]').count(), 2);
      await card(page).getByText('Both are mine.').waitFor();
      assert.equal(await card(page).getByText('$').count(), 0);
      assert.match(await block(page, 0).innerText(), /Run on laptop/);
      // As written: no link, no markup.
      assert.equal(await block(page, 1).locator('a, b').count(), 0);
      // From here its clock moves only by `runFor`, so the two seconds cannot pass by themselves.
      await page.clock.pauseAt((await page.evaluate(() => Date.now())) + 1000);
      for (const [i, command] of [KILL, SECOND].entries()) {
        await copy(page, i).click();
        await block(page, i).getByRole('button', {name: 'Copied'}).waitFor();
        assert.equal(await clipboard(page), command);
        await block(page, i).getByRole('status').filter({hasText: 'Copied'}).waitFor({state: 'attached'});
      }
      await page.clock.runFor(2100);
      // The page draws after the timer, over a channel the clock does not drive: a read at once can be early.
      await card(page).getByRole('button', {name: 'Copied'}).first().waitFor({state: 'detached'});
    }));

  test('Y copies the command, the focused one when it has the focus, and is in the keyboard help', () =>
    open(async page => {
      await card(page).focus();
      await page.keyboard.press('y');
      await block(page, 0).getByRole('button', {name: 'Copied'}).waitFor();
      assert.equal(await clipboard(page), KILL);
      await copy(page, 1).focus();
      await page.keyboard.press('y');
      await block(page, 1).getByRole('button', {name: 'Copied'}).waitFor();
      assert.equal(await clipboard(page), SECOND);
      // Typed into the field, it is a letter.
      await card(page).getByRole('textbox').fill('');
      await card(page).getByRole('textbox').press('y');
      assert.equal(await card(page).getByRole('textbox').inputValue(), 'y');
      await page.getByRole('heading', {level: 1}).click();
      await page.keyboard.press('?');
      await page.getByRole('dialog').getByText('Copy the command').waitFor();
    }));

  test('with no clipboard the press selects the command and says so, never "Copied"', () =>
    open(
      async page => {
        await copy(page, 1).click();
        await block(page, 1).getByText('Not copied: the browser gives this page no clipboard.').waitFor();
        assert.equal(await selected(page), SECOND);
        assert.equal(await card(page).getByRole('button', {name: 'Copied'}).count(), 0);
      },
      {isBare: true},
    ));

  test('characters a reader would not see are written out, and nothing offers to copy them', () =>
    open(
      async page => {
        assert.match(await block(page, 0).innerText(), /rm ⟨U\+202E⟩x⟨U\+200B⟩/);
        assert.equal(await block(page, 0).getByRole('button').count(), 0);
      },
      {context: '$ rm \u202ex\u200b'},
    ));

  test('backticks in the question and the facts are inline code', () =>
    open(
      async page => {
        const codes = await card(page).locator('code').allInnerTexts();
        for (const code of ['agent-fleet kill', 'https://example.com/x']) assert.ok(codes.includes(code), codes.join());
        assert.doesNotMatch(await card(page).innerText(), /`/);
        assert.equal(await card(page).locator('a[href="https://example.com/x"]').count(), 0);
      },
      {question: 'May you run `agent-fleet kill`?', context: 'It reads `https://example.com/x` once.\n$ laptop: ls'},
    ));

  test('a command written into the words of an older card gets its block, the words stay (#1992)', () => {
    const SSH = `ssh -t deploy@example.invalid 'cd /srv/shop && ./bin/migrate --apply'`;
    return open(
      async page => {
        assert.equal(await block(page, 0).locator('[data-command-text]').innerText(), SSH);
        await card(page).getByText('Open the Terminal on the Mac and paste:').waitFor();
        await copy(page, 0).click();
        assert.equal(await clipboard(page), SSH);
        assert.equal(await card(page).locator('[data-command]').count(), 1);
        assert.ok((await card(page).locator('code').allInnerTexts()).includes('git push --force'));
      },
      {question: 'May git push --force stay blocked?', context: `Open the Terminal on the Mac and paste: ${SSH}`},
    );
  });

  test('two commands each stand under the line that introduced them (#1992)', () =>
    open(
      async page => {
        const tops = [];
        for (const at of [card(page).getByText('On the server:'), block(page, 0), card(page).getByText('On the laptop:'), block(page, 1), card(page).getByText('Both ask once.')]) {
          tops.push((await at.boundingBox())!.y);
        }
        assert.deepEqual(tops, tops.toSorted((x, y) => x - y), tops.join());
      },
      {context: 'On the server: git -C /srv/shop pull --ff-only\nOn the laptop: ./dev up --all\nBoth ask once.'},
    ));

  for (const width of [1440, 390]) {
    test(`a long command is whole and inside its block at ${width} px`, () =>
      open(
        async page => {
          assert.equal(await block(page, 0).locator('[data-command-text]').innerText(), LONG);
          const fits = await block(page, 0).evaluate(node => [node, ...node.querySelectorAll('*')].every(n => getComputedStyle(n).overflowX === 'visible' || n.scrollWidth <= n.clientWidth));
          assert.ok(fits);
          assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
          const button = (await copy(page, 0).boundingBox())!;
          assert.ok(button.x + button.width <= width);
          if (width === 390) assert.ok(button.height >= 44, `${button.height}`);
          await copy(page, 0).click();
          await block(page, 0).getByRole('button', {name: 'Copied'}).waitFor();
          assert.equal(await clipboard(page), LONG);
        },
        {width, context: `$ laptop: ${LONG}`},
      ));
  }
});
