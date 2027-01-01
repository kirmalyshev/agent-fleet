// The Panes tab's terminal in a real browser, against a fake hub whose pane socket is played here. Invented content.
import assert from 'node:assert/strict';
import {test} from 'node:test';
import type {Locator, Page, WebSocketRoute} from 'playwright';
import {BOARD} from './fixture.ts';
import {goalsBoard} from './goalsFixture.ts';
import {fakeHub, unfold} from './harness.ts';
import {arrived} from './fakeHub.ts';
import {isWebKit} from './engine.ts';

const seat = {agent: 'agent:studio/acme/coordinator', role: 'root-coordinator', domain: null, host: 'studio', life: 'a', state: 'idle', reason: null};
let board = BOARD;
let panes: object[] = [seat];
const hub = fakeHub(path => (path === '/board' ? board : path === '/board/panes' ? {panes} : undefined));

const HISTORY = Array.from({length: 200}, (_, line) => `history line ${line + 1}`).join('\n');
const PHONE = {viewport: {width: 390, height: 844}, hasTouch: true, isMobile: true};
const DESK = {viewport: {width: 1440, height: 900}};

/** A whole screen as herdr writes one for a new size: synchronized, cleared, every row placed and filled to its width. */
const frame = (cols: number, rows: number) => {
  const screen = Array.from({length: rows}, (_, row) => `\x1b[${row + 1};1H\x1b[0;39;49m${`row ${row + 1} of ${cols}x${rows}`.padEnd(cols)}`).join('');
  const bytes = Buffer.from(`\x1b[?2026h\x1b[?25l\x1b[2J${screen}\x1b[0m\x1b[${rows};12H\x1b[?25h\x1b[?2026l\x1b[${rows};12H\x1b[?25h`);
  return JSON.stringify({type: 'terminal.frame', width: cols, height: rows, bytes: bytes.toString('base64')});
};

/** Panes, on the coordinator, with one live pane of 223 × 30, whose size the buttons change as the hub does. A Fit gives it
 * fewer columns and more rows, where xterm shifts the screen. */
/** `first`: what the hub says of itself before its first screen. */
async function live(page: Page, first: string[] = []) {
  const pane = {said: [] as unknown[], send: (_: string) => {}, close: () => {}, noneAbove: false};
  await page.routeWebSocket(/\/board\/pane\?/, (socket: WebSocketRoute) => {
    pane.send = message => socket.send(message);
    pane.close = () => void socket.close();
    socket.onMessage(said => {
      const input = JSON.parse(String(said));
      pane.said.push(input);
      if (input.type === 'history') socket.send(JSON.stringify({type: 'history', text: HISTORY, ...(pane.noneAbove && {none_above: true})}));
      if (input.type !== 'fit' && input.type !== 'release') return;
      socket.send(JSON.stringify({type: 'fit', on: input.type === 'fit'}));
      socket.send(input.type === 'fit' ? frame(input.cols, input.rows) : frame(223, 30));
    });
    for (const type of first) socket.send(JSON.stringify({type}));
    socket.send(frame(223, 30));
  });
  // The route reaches only a page loaded after it, so the test starts on another tab.
  await page.reload();
  await page.evaluate(() => void (location.hash = 'panes/coordinator'));
  return pane;
}

const rows = (page: Page) => page.locator('[data-pane] .xterm-rows > div');
/** Waits until the frame of the terminal's new height is painted, then reads the screen's ends. */
const shows = async (page: Page, is: (count: number) => boolean) => {
  let seen: string[] = [];
  for (const until = Date.now() + 5000; Date.now() < until; await page.waitForTimeout(50)) {
    seen = (await rows(page).allTextContents()).map(row => row.trim());
    if (is(seen.length) && seen.some(row => new RegExp(`^row ${seen.length} of \\d+x${seen.length}$`).test(row))) break;
  }
  assert.ok(is(seen.length), `${seen.length} rows`);
  assert.match(seen[0], new RegExp(`^row 1 of \\d+x${seen.length}$`));
  assert.match(seen.at(-1)!, new RegExp(`^row ${seen.length} of \\d+x${seen.length}$`));
};

for (const [width, height] of [[390, 844], [1440, 900]]) {
  test(`at ${width} px the first row stays first after Fit and Release`, () =>
    hub.open('#tab=kanban&token=good', {viewport: {width, height}}, async page => {
      await live(page);
      await shows(page, count => count === 30);
      await page.getByRole('button', {name: 'Fit to this screen'}).click();
      await shows(page, count => count > 30);
      // The size asked for fits the box in the font the terminal is drawn in (#2311).
      await page.waitForFunction(() => {
        const host = document.querySelector('[data-pane]')!;
        const screen = host.querySelector('.xterm-screen')!.getBoundingClientRect();
        return screen.width <= host.parentElement!.clientWidth && screen.height <= host.parentElement!.clientHeight;
      });
      await page.getByRole('button', {name: 'Release size'}).click();
      await shows(page, count => count === 30);
    }));
}

for (const [width, options] of [[390, PHONE], [1440, DESK]] as const) {
  test(`at ${width} px the address of an agent that is not listed opens nobody and says who (#2721)`, () =>
    hub.open('#tab=kanban&token=good', options, async page => {
      await live(page);
      await page.evaluate(() => void (location.hash = 'panes/stock-lead'));
      await page.getByText('stock-lead has no terminal here').first().waitFor();
      assert.equal(await page.locator('[data-pane]').count(), 0);
      assert.equal(await page.getByRole('textbox', {name: 'Message to the agent'}).count(), 0);
    }));
}

test('an agent that leaves while one types: nobody takes its place, and the letters typed on do nothing (#2719, #2721)', () =>
  hub
    .open('#tab=kanban&token=good', DESK, async page => {
      panes = [seat, {...seat, agent: 'agent:studio/acme/pay', role: 'domain-lead'}];
      const pane = await live(page);
      await page.evaluate(() => void (location.hash = 'panes/agent%3Astudio%2Facme%2Fpay'));
      await page.locator('[data-pane="agent:studio/acme/pay"] .xterm-screen').click();
      await page.keyboard.type('ls');
      panes = [seat];
      await page.getByText('No terminal: It is down or no longer a lead.').waitFor();
      const address = page.url();
      const said = pane.said.length;
      await page.keyboard.type('gic');
      await page.waitForTimeout(500);
      assert.equal(page.url(), address);
      assert.equal(await page.getByRole('dialog').count(), 0);
      assert.equal(await page.locator('[data-pane]').count(), 0);
      assert.equal(pane.said.length, said);
      await page.keyboard.press('Escape');
      await page.keyboard.type('gi');
      await page.waitForFunction(() => location.hash === '#inbox');
    })
    .finally(() => (panes = [seat])));

test('the terminal is drawn in a font the page has, Latin and Cyrillic', () =>
  hub.open('#tab=kanban&token=good', DESK, async page => {
    await live(page);
    await shows(page, count => count === 30);
    const asked = await page.locator('[data-pane] .xterm-rows').evaluate(node => getComputedStyle(node).fontFamily.split(',')[0].replaceAll('"', ''));
    assert.equal(await page.locator('[data-pane] .xterm-rows').evaluate(node => getComputedStyle(node).fontVariantLigatures), 'none');
    // Both faces of that name, one for each script.
    await page.waitForFunction(family => [...document.fonts].filter(face => face.family.replaceAll('"', '') === family && face.status === 'loaded').length === 2, asked);
    // A row no taller than the system's box-drawing letters.
    const line = await page.locator('[data-pane] .xterm-rows > div').first().evaluate(row => row.getBoundingClientRect().height / Number.parseFloat(getComputedStyle(row.parentElement!).fontSize));
    assert.ok(line <= 1.2, `a row is ${line} em high`);
  }));

/** A finger drag down (`by` > 0) or up, from the middle of what `at` finds. */
async function drag(page: Page, at: Locator, by: number) {
  const box = (await at.boundingBox())!;
  const x = box.x + box.width / 2;
  const y = box.y + Math.min(box.height, 300) / 2;
  const session = await page.context().newCDPSession(page);
  const touch = (type: 'touchStart' | 'touchMove' | 'touchEnd', at?: number) => session.send('Input.dispatchTouchEvent', {type, touchPoints: at === undefined ? [] : [{x, y: at}]});
  await touch('touchStart', y);
  for (let step = 1; step <= 10; step++) await touch('touchMove', y + (by * step) / 10);
  await touch('touchEnd');
  await session.detach();
}

test('History of a pane that keeps nothing above its screen says so (#3253)', () =>
  hub.open('#tab=kanban&token=good', DESK, async page => {
    const pane = await live(page);
    const said = page.getByText('Nothing is kept above this screen.');
    await page.getByRole('button', {name: 'History'}).click();
    await page.getByText('history line 200').waitFor();
    assert.equal(await said.count(), 0);
    await page.getByRole('button', {name: 'Jump to live'}).click();
    pane.noneAbove = true;
    await page.getByRole('button', {name: 'History'}).click();
    await said.waitFor();
    await page.getByRole('button', {name: 'Jump to live'}).click();
    await said.waitFor({state: 'detached'});
  }));

test('on a phone Read says it in one line, and History under Screen in full (#3253)', () =>
  hub.open('#tab=kanban&token=good', PHONE, async page => {
    const pane = await live(page, ['answers', 'composes']);
    pane.noneAbove = true;
    const said = page.locator('[data-none-above]');
    await said.waitFor();
    assert.equal(await said.textContent(), 'Nothing is kept above this screen.');
    await page.getByText('Screen', {exact: true}).click();
    await said.waitFor({state: 'detached'});
    // A phone's Screen has no button for it: a finger dragged down at the top reads back.
    await drag(page, page.locator('[data-pane]'), 200);
    await said.waitFor();
    assert.match((await said.textContent())!, /fullscreen renderer/);
    // Chrome says so of a drag that is synthesized while it scrolls.
  }, /cancel a touchmove/));

test('on a phone a finger drag scrolls History', () =>
  hub.open('#tab=kanban&token=good', {...PHONE, viewport: {width: 390, height: 500}}, async page => {
    await live(page);
    await page.getByRole('button', {name: 'History'}).click();
    // History is the second terminal in the box; the live one is hidden.
    const box = page.locator('[data-pane] + div').locator('..');
    const last = page.getByText('history line 200');
    await last.waitFor();
    const top = () => box.evaluate(node => node.scrollTop);
    await page.waitForFunction(node => node!.scrollTop > 0, await box.elementHandle());
    const end = await top();
    assert.equal(end, await box.evaluate(node => node.scrollHeight - node.clientHeight), 'opens at the newest line');
    assert.equal(await page.evaluate(() => scrollY), 0);
    await drag(page, box, 200);
    await page.waitForFunction(([node, was]) => (node as Element).scrollTop < (was as number) - 100, [await box.elementHandle(), end] as const);
    assert.equal(await page.evaluate(() => scrollY), 0, 'the page stayed');
  }));

test('the key row sends what typed keys send, is 44 px high, and leaves the focus in the terminal', () =>
  hub.open('#tab=kanban&token=good', PHONE, async page => {
    const pane = await live(page);
    await shows(page, count => count === 30);
    await page.locator('[data-pane]').tap();
    const focused = () => page.evaluate(() => document.activeElement?.className);
    assert.equal(await focused(), 'xterm-helper-textarea');
    const lines = new Set<number>();
    for (const name of ['Esc', 'Ctrl+C', 'Tab', 'Up', 'Down', 'Left', 'Right']) {
      const button = page.getByRole('button', {name, exact: true});
      const box = (await button.boundingBox())!;
      assert.equal(box.height, 44, name);
      assert.ok(box.x + box.width <= 390, `${name} is on screen`);
      lines.add(box.y);
      await button.tap();
      assert.equal(await focused(), 'xterm-helper-textarea', name);
    }
    assert.equal(lines.size, 1, 'the keys are one row');
    const sent = [
      {type: 'text', text: '\x1b'},
      {type: 'text', text: '\x03'},
      {type: 'text', text: '\t'},
      ...['up', 'down', 'left', 'right'].map(key => ({type: 'key', key})),
    ];
    await arrived(pane.said, sent.length);
    assert.deepEqual(pane.said, sent);
    // The keyboard's own say the same, after a Fit too: the reset there takes no mode herdr had sent.
    await page.getByRole('button', {name: 'Fit to this screen'}).tap();
    await shows(page, count => count > 30);
    await page.locator('[data-pane]').tap();
    // The Fit's own message too, or it lands in the emptied list.
    await arrived(pane.said, sent.length + 1);
    pane.said.length = 0;
    for (const key of ['Escape', 'Control+c', 'Tab', 'ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight']) await page.keyboard.press(key);
    await arrived(pane.said, sent.length);
    assert.deepEqual(pane.said, sent);
    // The input line, the pane's last row, and the keys under it are on the screen.
    assert.ok((await rows(page).last().boundingBox())!.y < 844);
    const key = (await page.getByRole('button', {name: 'Esc'}).boundingBox())!;
    assert.ok(key.y + key.height <= 844, `the key row ends at ${key.y + key.height}`);
  }));

test('a screen without touch has no key row, and the limits are behind one button', () =>
  hub.open('#tab=kanban&token=good', DESK, async page => {
    await live(page);
    await shows(page, count => count === 30);
    assert.equal(await page.getByRole('button', {name: 'Esc'}).count(), 0);
    assert.equal(await page.getByText('herdr, tmux and Orca panes', {exact: false}).count(), 0);
    for (const name of ['Keys', 'Jump']) assert.equal(await page.getByRole('button', {name}).count(), 0, name);
    await page.getByRole('button', {name: 'Limits'}).click();
    await page.getByText('are only their screen').waitFor();
    await page.getByText('Fitting also changes').waitFor();
  }));

test('a phone hides the hint, not a refusal or a lost connection', () =>
  hub.open('#tab=kanban&token=good', PHONE, async page => {
    const pane = await live(page);
    await shows(page, count => count === 30);
    for (const hint of ['Fitting also changes', 'Watching.']) assert.equal(await page.getByText(hint).count(), 0, hint);
    pane.send(JSON.stringify({type: 'refused', reason: 'another agent is in the pane'}));
    await page.getByText('Not typed: another agent is in the pane.').waitFor();
    pane.send(JSON.stringify({type: 'gone', reason: 'the agent left the pane'}));
    await page.getByText('The agent left the pane. Reconnecting.').waitFor();
  }));

test('the light theme colours the terminal for a light screen, and the dark one as sent', () =>
  hub.open('#tab=kanban&token=good', DESK, async page => {
    await live(page);
    await shows(page, count => count === 30);
    const back = () => page.locator('[data-pane]').locator('..').evaluate(node => getComputedStyle(node).backgroundColor);
    await page.getByRole('button', {name: 'Switch to light mode'}).or(page.getByRole('button', {name: 'Switch to dark mode'})).first().waitFor();
    if (await page.getByRole('button', {name: 'Switch to light mode'}).count()) await page.getByRole('button', {name: 'Switch to light mode'}).click();
    await page.waitForFunction(() => getComputedStyle(document.querySelector('[data-pane]')!.parentElement!).backgroundColor === 'rgb(253, 252, 255)');
    await page.getByRole('button', {name: 'Switch to dark mode'}).click();
    await page.waitForFunction(() => getComputedStyle(document.querySelector('[data-pane]')!.parentElement!).backgroundColor === 'rgb(17, 15, 24)');
    assert.equal(await back(), 'rgb(17, 15, 24)');
  }));

/** One more write at the pane's own size. */
const writes = (text: string) => JSON.stringify({type: 'terminal.frame', width: 223, height: 30, bytes: Buffer.from(text).toString('base64')});

test('the terminal made anew under the one who types keeps the keys: the system turns dark (#2719)', () =>
  hub.open('#tab=kanban&token=good', {...DESK, colorScheme: 'light'}, async page => {
    const pane = await live(page);
    await page.locator('[data-pane] .xterm-screen').click();
    const fill = () => page.locator('[data-pane] .xterm-scrollable-element').evaluate(node => getComputedStyle(node).backgroundColor);
    const light = await fill();
    await page.emulateMedia({colorScheme: 'dark'});
    await page.waitForFunction(was => getComputedStyle(document.querySelector('[data-pane] .xterm-scrollable-element')!).backgroundColor !== was, light);
    await page.getByText('Typing goes to this pane.').waitFor();
    const address = page.url();
    await page.keyboard.type('gi');
    await page.waitForTimeout(300);
    assert.equal(page.url(), address);
    assert.deepEqual(pane.said.flatMap(m => ((m as {type: string}).type === 'text' ? [(m as {text: string}).text] : [])), ['g', 'i']);
  }));

// A program that prints what its terminal answered a colour query sets that colour (#1850).
test('a colour the program sets is not taken: the theme keeps both, so text stays readable', () =>
  hub.open('#tab=kanban&token=good', DESK, async page => {
    const pane = await live(page);
    await shows(page, count => count === 30);
    const colours = () =>
      page.locator('[data-pane]').evaluate(node => [getComputedStyle(node.querySelector('.xterm-scrollable-element')!).backgroundColor, getComputedStyle(node.querySelector('.xterm-rows')!).color]);
    for (const theme of ['light', 'dark']) {
      const other = page.getByRole('button', {name: `Switch to ${theme} mode`});
      await page.getByRole('button', {name: /^Switch to (light|dark) mode$/}).waitFor();
      if (await other.count()) await other.click();
      await shows(page, count => count === 30);
      const before = await colours();
      pane.send(writes('\x1b]11;rgb:0000/0000/0000\x07\x1b]10;#000000\x07\x1b]4;7;#000000\x1b\\\x1b[1;1Hset'));
      await page.locator('[data-pane] .xterm-rows').getByText('set').waitFor();
      assert.deepEqual(await colours(), before, theme);
    }
  }));

test('an emoji takes the two cells the program counts for it', () =>
  hub.open('#tab=kanban&token=good', DESK, async page => {
    const pane = await live(page);
    await shows(page, count => count === 30);
    // Placed at the third column: right after an emoji of two cells, one space after one of one.
    pane.send(writes('\x1b[1;1H\x1b[2K🚀\x1b[1;3Hz✅\x1b[1;6Hz'));
    await page.waitForFunction(() => document.querySelector('[data-pane] .xterm-rows > div')!.textContent!.includes('z'));
    assert.equal((await rows(page).first().textContent())!.trimEnd(), '🚀z✅z');
  }));

test('a phone picks Read or Screen with a finger, and a press on Read reads again', () =>
  hub.open('#tab=kanban&token=good', PHONE, async page => {
    const pane = await live(page);
    await shows(page, count => count === 30);
    pane.send(JSON.stringify({type: 'composes'}));
    const read = page.getByRole('radio', {name: 'Read'});
    await read.waitFor();
    const asks = () => pane.said.filter(input => (input as {type: string}).type === 'history').length;
    await page.getByText('history line 200').first().waitFor();
    const before = asks();
    await read.tap();
    // A reading is asked for no more than every 2 s.
    for (const until = Date.now() + 5000; asks() === before && Date.now() < until; ) await page.waitForTimeout(50);
    assert.ok(asks() > before, `${asks()} asks after ${before}`);
    await page.getByText('history line 200').first().waitFor();
    const style = (at: Locator) => at.evaluate(node => [getComputedStyle(node).fontSize, node.getBoundingClientRect().height] as const);
    const [size, height] = await style(read);
    const [button] = await style(page.getByRole('button', {name: 'Fit to this screen'}));
    assert.equal(size, button);
    assert.ok(height >= 44, `${height} px`);
  }));

test('a phone opens Panes on the list, and a row opens that agent without the bar', () =>
  hub.open('#tab=panes&token=good', PHONE, async page => {
    await page.routeWebSocket(/\/board\/pane\?/, () => {});
    await page.getByRole('heading', {name: 'Panes'}).waitFor();
    // The list's row, not the bar's Coordinator.
    await page.locator('a[href="#panes/coordinator"]').click();
    await page.getByRole('button', {name: 'Back'}).waitFor();
    assert.equal(await page.getByRole('link', {name: /^More/}).count(), 0);
    await page.getByRole('button', {name: 'Back'}).click();
    await page.getByRole('link', {name: /^More/}).waitFor();
  }));

const termAsked = () => hub.asked.filter(path => path === '/board/app/test/term.js').length;

test('the terminal’s code is asked for when a pane is first shown, and once', () => {
  hub.asked.length = 0;
  return hub.open('#tab=kanban&token=good', DESK, async page => {
    await page.getByRole('heading', {name: 'Kanban'}).waitFor();
    assert.equal(termAsked(), 0);
    await live(page);
    await shows(page, count => count === 30);
    await page.getByRole('button', {name: 'History'}).click();
    await page.getByText('history line 200').waitFor();
    assert.equal(termAsked(), 1);
  });
});

test('a hub with another build has no code for the pane, which says so and offers Reload, with no reload of its own', () =>
  hub.open('#tab=kanban&token=good', DESK, async page => {
    await page.route('**/board/app/*/term.js', route => route.fulfill({status: 404}));
    await live(page);
    let loads = 0;
    page.on('load', () => loads++);
    await page.getByText('The terminal did not load.').waitFor();
    // Asked again meanwhile, and no reload of its own.
    await page.clock.runFor(10_000);
    assert.equal(loads, 0);
    await page.getByRole('button', {name: 'Reload'}).click();
    await page.getByText('The terminal did not load.').waitFor();
    assert.equal(loads, 1);
  }, /status of 404/));

test('a hub that does not answer for the code is asked again, with no reload', () =>
  hub.open('#tab=kanban&token=good', DESK, async page => {
    let isDown = true;
    await page.route('**/board/app/*/term.js', route => (isDown ? route.fulfill({status: 503}) : route.fallback()));
    await live(page);
    let loads = 0;
    page.on('load', () => loads++);
    await page.getByText('The terminal did not load.').waitFor();
    isDown = false;
    for (const end = Date.now() + 10_000; !(await rows(page).count()) && Date.now() < end; ) await page.clock.runFor(2000);
    await shows(page, count => count === 30);
    assert.equal(loads, 0);
  }, /status of 503/));

const MOD_K = process.platform === 'darwin' ? 'Meta+k' : 'Control+k';
const LONG_QUESTION = `The export has two formats and the invoices need one of them. ${'The finance team reads both today, and each has a cost. '.repeat(8)}`;
/** The coordinator's own question, on the board only while a test runs. */
async function asking(item: object, run: () => Promise<void>) {
  board = {...BOARD, inbox: [{id: 'q9', ...item}]} as typeof BOARD;
  try {
    await run();
  } finally {
    board = BOARD;
  }
}
const ask = {by: seat.agent, question: 'Keep the export?', options: ['Yes', 'No'], since: '2026-01-01T00:00:00Z'};

for (const [where, view] of [['a desktop', DESK], ['a phone', PHONE]] as const) {
  const onAgent = (run: (page: Page) => Promise<void>) =>
    hub.open('#tab=kanban&token=good', view, async page => {
      await live(page);
      await run(page);
    });
  const card = (page: Page) => page.locator('[data-talk] [data-card="q9"]');
  const answer = (page: Page) => page.getByRole('button', {name: 'Answer', exact: true}).click();

  test(`on ${where} a long question shows its text and context under the terminal`, () =>
    asking({ask: {...ask, question: LONG_QUESTION, context: 'Context: the month closes on Friday.'}, gone: {why: 'down', at: '2026-01-01T00:00:00Z'}}, () =>
      onAgent(async page => {
        await answer(page);
        await card(page).getByText('the invoices need one of them').waitFor();
        await card(page).getByText('the month closes on Friday').waitFor();
        const option = (await card(page).getByRole('listitem').filter({hasText: 'Yes'}).boundingBox())!;
        if (where === 'a phone') assert.ok(option.height >= 44, `an option is ${option.height} px high`);
      }),
    ));

  test(`on ${where} a command to run has its block with Copy under the terminal`, () =>
    asking({ask: {...ask, question: 'Run `make release`?', context: '$ studio: make release'}}, () =>
      onAgent(async page => {
        await answer(page);
        await card(page).locator('[data-command]').getByRole('button', {name: 'Copy'}).waitFor();
        await card(page).getByText('make release', {exact: true}).first().waitFor();
        if (where === 'a phone') return;
        await page.context().grantPermissions(isWebKit ? ['clipboard-read'] : ['clipboard-read', 'clipboard-write']);
        await card(page).focus();
        await page.keyboard.press('y');
        await card(page).getByRole('button', {name: 'Copied'}).waitFor();
        // The row in the list reads the question as words.
        assert.equal(await page.locator('[data-talk] [data-ask-line]').count(), 0, 'the card stands for the line');
      }),
    ));

  test(`on ${where} an answered question stays answered, and a change says what it replaces`, () =>
    asking({ask, answer: {answer: 'Yes', approve: false, at: new Date().toISOString()}}, () =>
      onAgent(async page => {
        const posts: {replaces?: string; answer: string}[] = [];
        await page.route('**/board/answer', route => {
          posts.push(route.request().postDataJSON());
          return route.fulfill({json: {}});
        });
        const line = page.locator('[data-talk] [data-ask-line="q9"]');
        await line.getByText('Answered: Yes').waitFor();
        assert.equal(await card(page).count(), 0);
        await line.getByRole('button', {name: 'Change'}).click();
        // No answer is taken for half a second after the card moved.
        await page.waitForTimeout(600);
        await card(page).getByRole('button', {name: /No/}).click();
        await page.waitForTimeout(500);
        assert.deepEqual(posts.map(p => [p.answer, p.replaces]), [['No', 'Yes']]);
      }),
    ));
}

test('a first answer that failed on a card the hub lists no more marks nobody as asking, and a newer question goes before it (#3114)', () =>
  asking({ask}, () =>
    hub.open('#tab=kanban&token=good', DESK, async page => {
      await live(page);
      await page.route('**/board/answer', route => route.abort());
      const card = (id: string) => page.locator(`[data-talk] [data-card="${id}"]`);
      const marked = page.locator('[data-talk] nav').getByLabel('needs you');
      await marked.waitFor();
      await page.getByRole('button', {name: 'Answer', exact: true}).click();
      // No answer is taken for half a second after the card moved.
      await page.waitForTimeout(600);
      await card('q9').getByRole('button', {name: /Yes/}).click();
      await card('q9').getByText('Not saved: The hub is unreachable.').waitFor();
      // Answered elsewhere and long over: the copy alone is left, drawn and asking for nobody.
      board = {...BOARD, inbox: []} as typeof BOARD;
      await marked.waitFor({state: 'detached', timeout: 15_000});
      await card('q9').getByText('Not saved: The hub is unreachable.').waitFor();
      board = {...BOARD, inbox: [{id: 'q10', ask: {...ask, question: 'Drop the old export?', since: '2026-01-02T00:00:00Z'}}]} as typeof BOARD;
      await marked.waitFor({timeout: 15_000});
      await page.getByText('Drop the old export?').first().waitFor();
      assert.equal(await card('q9').count(), 0);
    }, /Failed to load resource|ERR_FAILED/)));

test('a board chord pressed in the terminal stays on the board, and another one reaches the pane', () =>
  hub.open('#tab=kanban&token=good', DESK, async page => {
    const pane = await live(page);
    await shows(page, count => count === 30);
    await page.locator('[data-pane]').click();
    pane.said.length = 0;
    const help = page.getByRole('dialog', {name: 'Keyboard shortcuts'});
    await page.keyboard.press('Alt+/');
    await help.getByText('Next agent that waits for you').waitFor();
    await page.keyboard.press('Escape');
    await help.waitFor({state: 'hidden'});
    // Main's Cmd/Ctrl+K, taken from the terminal on this tab.
    await page.locator('[data-pane]').click();
    await page.keyboard.press(MOD_K);
    await page.getByRole('dialog', {name: 'Command menu'}).waitFor();
    // Under a dialog no chord of the tab moves anything.
    await page.keyboard.press('Alt+t');
    await page.keyboard.press('Escape');
    await page.getByRole('dialog', {name: 'Command menu'}).waitFor({state: 'hidden'});
    assert.deepEqual(pane.said, []);
    await page.locator('[data-pane]').click();
    await page.keyboard.press('Alt+x');
    await page.waitForTimeout(200);
    assert.equal(pane.said.length, 1);
  }));

test('after a jump by name the list again puts who needs you first', async () => {
  const lead = (name: string) => ({...seat, agent: `agent:studio/acme/${name}`, role: 'domain-lead'});
  const names = (page: Page) => page.locator('[data-talk] nav a').allInnerTexts().then(texts => texts.map(t => /[ab]-lead|Coordinator/.exec(t)?.[0]));
  panes = [seat, lead('a-lead'), lead('b-lead')];
  try {
    await hub.open('#tab=kanban&token=good', DESK, async page => {
      await live(page);
      await page.getByRole('link', {name: /b-lead/}).waitFor();
      await page.keyboard.press(MOD_K);
      await page.getByPlaceholder(/Go to a tab/).fill('a-lead');
      await page.getByRole('option', {name: /a-lead/}).first().waitFor();
      // Enter takes the highlighted one, which the menu sets after it has drawn the list.
      await page.waitForFunction(() => {
        const at = document.querySelector('dialog[open] [aria-activedescendant]')?.getAttribute('aria-activedescendant');
        return !!at && document.getElementById(at)?.textContent?.includes('a-lead');
      });
      await page.keyboard.press('Enter');
      await page.locator('[data-talk] [data-split$="a-lead"]').waitFor();
      panes = [seat, lead('a-lead'), {...lead('b-lead'), state: 'blocked'}];
      await page.waitForFunction(() => document.querySelectorAll('[data-talk] nav a')[1]?.textContent?.includes('b-lead'), null, {timeout: 8000});
      assert.deepEqual(await names(page), ['Coordinator', 'b-lead', 'a-lead']);
    });
  } finally {
    panes = [seat];
  }
});

for (const [width, height] of [[390, 844], [1440, 500], [1440, 900]]) {
  test(`at ${width} × ${height} a wide pane keeps a readable font, scrolls sideways and shows its last row`, () =>
    hub.open('#tab=kanban&token=good', {viewport: {width, height}}, async page => {
      await live(page);
      await shows(page, count => count === 30);
      await page.waitForTimeout(200);
      const seen = await page.locator('[data-pane]').evaluate(host => {
        const box = host.parentElement!;
        const last = host.querySelector('.xterm-rows > div:last-child')!.getBoundingClientRect();
        box.scrollLeft = box.scrollWidth;
        return {
          font: parseFloat(getComputedStyle(host.querySelector('.xterm-rows')!).fontSize),
          scrolled: box.scrollLeft,
          below: last.bottom - box.getBoundingClientRect().bottom,
        };
      });
      assert.ok(seen.font >= 12, `${seen.font} px`);
      assert.ok(seen.scrolled > 0, 'it scrolls sideways');
      assert.ok(seen.below <= 0, `the last row is ${seen.below} px under the box`);
    }));
}

test('a pane that is only read says so, and offers no history or resize', () =>
  hub.open('#tab=kanban&token=good', DESK, async page => {
    const pane = await live(page);
    await shows(page, count => count === 30);
    pane.send(JSON.stringify({type: 'reads'}));
    await page.getByText('The screen is read about once a second.').waitFor();
    for (const name of ['History', 'Fit to this screen']) assert.equal(await page.getByRole('button', {name}).count(), 0, name);
    assert.equal(await page.getByText('Fitting also changes').count(), 0);
  }));

// What a socket says before its first frame, and whether the page may then type (#804).
const SAYS: [said: string[], isShut: boolean][] = [
  [[], false],
  [['reads', 'answers', 'composes'], false],
  [['reads', 'answers'], true],
  [['answers', 'composes'], false],
];
const APP_ONLY = 'Only to read here: type in the app';

test('a pane told reads and answers and no composes types nothing, at each socket’s own first frame (#804)', () =>
  hub.open('#tab=kanban&token=good', PHONE, async page => {
    let says: string[] = [];
    let heard: {type: string}[] = [];
    let close = () => {};
    let sockets = 0;
    await page.routeWebSocket(/\/board\/pane\?/, (socket: WebSocketRoute) => {
      sockets++;
      heard = [];
      close = () => void socket.close();
      socket.onMessage(message => heard.push(JSON.parse(String(message))));
      for (const type of says) socket.send(JSON.stringify({type}));
      socket.send(frame(80, 20 + sockets));
    });
    const check = async (said: string[], isShut: boolean) => {
      const name = said.join('+') || 'nothing';
      await rows(page).filter({hasText: `row 1 of 80x${20 + sockets}`}).first().waitFor();
      const line = page.getByText(APP_ONLY);
      await (isShut ? line.waitFor() : line.waitFor({state: 'detached'}));
      assert.equal(await page.getByRole('button', {name: 'Esc'}).count(), isShut ? 0 : 1, name);
      assert.equal(await page.getByText('The screen is read about once a second.').count(), said.includes('reads') ? 1 : 0, name);
      await page.locator('[data-pane] .xterm-screen').click();
      await page.keyboard.type('q');
      await page.locator('[data-pane] textarea').evaluate(at => {
        const data = new DataTransfer();
        data.setData('text/plain', 'pasted');
        at.dispatchEvent(new ClipboardEvent('paste', {clipboardData: data, bubbles: true, cancelable: true}));
      });
      await page.waitForTimeout(100);
      const typed = heard.filter(one => one.type === 'text' || one.type === 'paste');
      assert.equal(typed.length, isShut ? 0 : 2, `${name}: ${JSON.stringify(heard)}`);
    };
    says = SAYS[0]![0];
    await page.reload();
    await page.evaluate(() => void (location.hash = 'panes/coordinator'));
    while (!sockets) await page.waitForTimeout(50);
    await check(...SAYS[0]!);
    // Each next socket is another case: what the last one said is forgotten.
    for (const one of [...SAYS.slice(1), SAYS[2]!, SAYS[0]!]) {
      says = one[0];
      const before = sockets;
      close();
      while (sockets === before) await page.waitForTimeout(50);
      await check(...one);
    }
  }));

test('Panes keeps Start new, and J, K and Enter open a tab', async () => {
  const lead = {...seat, agent: 'agent:studio/acme/a-lead', role: 'domain-lead'};
  panes = [seat, lead];
  board = {...BOARD, given: {coordinator: null, sent: []}} as typeof BOARD;
  try {
    await hub.open('#tab=kanban&token=good', DESK, async page => {
      await live(page);
      await page.getByRole('button', {name: /^Start new/}).waitFor();
      // The tabs J moves over come with the list of panes, which the title line does not wait for.
      await page.locator('[data-row][href$="a-lead"]').waitFor();
      await page.keyboard.press('j');
      await page.keyboard.press('j');
      await page.keyboard.press('Enter');
      await page.locator('[data-talk] [data-split$="a-lead"]').waitFor();
    });
    await hub.open('#tab=panes&token=good', PHONE, async page => {
      await page.getByRole('link', {name: /a-lead/}).waitFor();
      await page.getByRole('button', {name: /^Start new/}).waitFor();
      await page.getByRole('button', {name: /^Switch to/}).waitFor();
    });
  } finally {
    panes = [seat];
    board = BOARD;
  }
});

// Playwright has no on-screen keyboard: what iOS tells the page about one is told by hand (#1669).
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
/** `at` comes to lie whole inside what is seen, with nothing over it. */
const inSight = async (page: Page, at: Locator, height: number, top = 0) => {
  await page.waitForFunction(
    ([node, top, height]) => {
      const r = (node as Element).getBoundingClientRect();
      return r.height > 0 && r.top >= (top as number) && r.bottom <= (top as number) + (height as number) && [r.top + 2, r.bottom - 2].every(y => (node as Element).contains(document.elementFromPoint(r.left + Math.min(r.width / 2, 20), y)));
    },
    [await at.elementHandle(), top, height] as const,
    {timeout: 5000},
  );
};

test('with a phone keyboard up the terminal keeps its input line and keys in sight, and the question its note and Send', () =>
  asking({ask}, () =>
    hub.open('#tab=kanban&token=good', PHONE, async page => {
      const pane = await live(page);
      await shows(page, count => count === 30);
      const card = page.locator('[data-talk] [data-card="q9"]');
      const key = page.getByRole('button', {name: 'Esc'});
      await page.getByRole('button', {name: 'Answer', exact: true}).tap();
      for (const top of [0, 60]) {
        await page.locator('[data-pane]').tap();
        await keyboard(page, 420, top);
        await inSight(page, page.getByRole('button', {name: 'Back'}), 420, top);
        await inSight(page, key, 420, top);
        // xterm lays layers over its rows: the input line is measured against the box that scrolls it.
        await page.waitForFunction(
          ([top]) => {
            const box = document.querySelector('[data-pane]')!.parentElement!.getBoundingClientRect();
            const last = document.querySelector('[data-pane] .xterm-rows > div:last-child')!.getBoundingClientRect();
            return box.top >= top && box.bottom <= top + 420 && last.top >= box.top && last.bottom <= box.bottom;
          },
          [top] as const,
          {timeout: 5000},
        );
        assert.equal(await card.isVisible(), false);
        await keyboard(page, 844);
        await card.waitFor();
      }
      const note = card.getByRole('textbox');
      await note.fill('Keep the old format too.');
      await note.focus();
      await keyboard(page, 420, 60);
      await inSight(page, page.getByRole('button', {name: 'Back'}), 420, 60);
      await inSight(page, note, 420, 60);
      await inSight(page, card.getByRole('button', {name: 'Send my words', exact: true}), 420, 60);
      await keyboard(page, 844);
      await inSight(page, page.locator('[data-talk]'), 844);
      await shows(page, count => count === 30);
      assert.deepEqual(pane.said, [], 'the pane was sent nothing');
    }),
  ));

test('with a phone keyboard up the note that grows as it is typed keeps its Send whole', () =>
  asking({ask: {...ask, question: LONG_QUESTION}}, () =>
    hub.open('#tab=kanban&token=good', PHONE, async page => {
      await live(page);
      await shows(page, count => count === 30);
      const card = page.locator('[data-talk] [data-card="q9"]');
      await page.getByRole('button', {name: 'Answer', exact: true}).tap();
      const note = card.getByRole('textbox');
      const send = card.getByRole('button', {name: 'Send my words', exact: true});
      await note.focus();
      await keyboard(page, 420);
      await inSight(page, note, 420);
      // Where Safari leaves it: the note's row at the very foot of what scrolls. Chromium leaves room under it.
      await note.evaluate(node => node.closest('[data-keep-seen]')!.scrollIntoView({block: 'end'}));
      await page.keyboard.type('ab');
      await inSight(page, send, 420);
      await note.fill(Array.from({length: 12}, (_, i) => `line ${i + 1}`).join('\n'));
      await inSight(page, send, 420);
    }),
  ));

for (const [where, view] of [['1440', DESK], ['390', PHONE]] as const) {
  test(`at ${where} px a question is one line, and Answer opens its card until Escape or the answer`, () =>
    asking({ask: {...ask, question: LONG_QUESTION}}, () =>
      hub.open('#tab=kanban&token=good', view, async page => {
        await live(page);
        await shows(page, count => count === 30);
        const line = page.locator('[data-talk] [data-ask-line="q9"]');
        const card = page.locator('[data-talk] [data-card="q9"]');
        const terminal = () => page.locator('[data-pane]').locator('..').boundingBox().then(box => box!);
        await line.waitFor();
        assert.equal(await card.count(), 0, 'no card unasked');
        const closed = await terminal();
        const row = (await line.boundingBox())!;
        assert.ok(row.height <= 52, `the line is ${row.height} px high`);
        for (const name of ['Answer', 'Open in Inbox']) {
          const cut = await line.getByRole(name === 'Answer' ? 'button' : 'link', {name, exact: true}).evaluate(node => [node, ...node.querySelectorAll('*')].some(n => n.scrollWidth > n.clientWidth && getComputedStyle(n).overflowX === 'hidden'));
          assert.equal(cut, false, `${name} is whole`);
        }
        assert.ok(row.y >= closed.y + closed.height, 'under the terminal');
        if (where === '390') assert.ok(row.y + row.height <= (await page.getByRole('button', {name: 'Esc'}).boundingBox())!.y, 'above the keys');
        assert.equal(await line.getByRole('link', {name: 'Open in Inbox'}).getAttribute('href'), '#inbox/q9');
        await line.getByRole('button', {name: 'Answer', exact: true}).click();
        await card.waitFor();
        assert.equal(await line.count(), 0);
        assert.ok((await terminal()).height < closed.height);
        await page.keyboard.press('Escape');
        await card.waitFor({state: 'detached'});
        await line.waitFor();
        await page.waitForFunction(height => document.querySelector('[data-pane]')!.parentElement!.getBoundingClientRect().height === height, closed.height);
        // After the answer only what is on its way is left, with its Undo.
        await page.route('**/board/answer', route => route.fulfill({json: {}}));
        await line.getByRole('button', {name: 'Answer', exact: true}).click();
        await page.waitForTimeout(600);
        await card.getByRole('button', {name: /Yes/}).click();
        await page.waitForFunction(() => !document.querySelector('[data-talk] [data-card][data-open]'));
      }),
    ));

  test(`at ${where} px the menu and the tabs are as the person left them`, () =>
    hub.open('#tab=kanban&token=good', view, async page => {
      await live(page);
      await shows(page, count => count === 30);
      if (where === '390') return void (await page.getByRole('link', {name: /^Panes/}).waitFor({state: 'detached'}));
      await unfold(page);
      const menu = () => page.getByRole('link', {name: /^Kanban/}).boundingBox().then(box => box!.width);
      const open = await menu();
      assert.ok(open > 150, `opening Panes folded nothing: ${open} px`);
      await page.getByText(/^Live · /).waitFor();
      const tab = (await page.getByRole('navigation', {name: 'Agents'}).getByRole('link', {name: /Coordinator/}).boundingBox())!;
      assert.ok(tab.y + tab.height <= (await page.locator('[data-pane]').boundingBox())!.y, 'the agents are above the terminal');
      await page.getByRole('button', {name: /Collapse|Expand/}).click();
      await page.waitForFunction(() => document.querySelector('a[href="#kanban"]')!.getBoundingClientRect().width < 60);
      await page.evaluate(() => void (location.hash = 'kanban'));
      await page.getByRole('heading', {level: 1, name: 'Kanban'}).waitFor();
      assert.ok((await menu()) < 60, 'one choice for every tab');
      await page.reload();
      await page.getByRole('heading', {level: 1, name: 'Kanban'}).waitFor();
      assert.ok((await menu()) < 60, 'kept over a reload');
    }));
}

test('a file picked at a terminal is uploaded and then pasted by its name', () =>
  hub.open('#tab=kanban&token=good', DESK, async page => {
    await page.route(/\/files\?name=/, route => route.fulfill({json: {file: 'f.txt', name: 'n', marker: 'm'}}));
    const pane = await live(page);
    await shows(page, count => count === 30);
    await page.locator('[data-talk] input[type=file]').first().setInputFiles({name: 'n.txt', mimeType: 'text/plain', buffer: Buffer.from('words')});
    await arrived(pane.said, 1);
    assert.deepEqual(pane.said, [{type: 'file', file: 'f.txt'}]);
    assert.equal(await page.locator('[data-attached]').count(), 0);
  }));

test('a picture pasted into the terminal goes as a file, and copied text still goes as text', () =>
  hub.open('#tab=kanban&token=good', DESK, async page => {
    await page.route(/\/files\?name=/, route => route.fulfill({json: {file: 'f.png', name: 'n', marker: 'm'}}));
    const pane = await live(page);
    await shows(page, count => count === 30);
    for (const isFile of [true, false]) {
      await page.locator('[data-pane] textarea').evaluate((area, isFile) => {
        const data = new DataTransfer();
        if (isFile) data.items.add(new File(['bytes'], 'n.png', {type: 'text/plain'}));
        else data.setData('text/plain', 'words');
        area.dispatchEvent(new ClipboardEvent('paste', {clipboardData: data, bubbles: true, cancelable: true}));
      }, isFile);
      await arrived(pane.said, isFile ? 1 : 2);
    }
    assert.deepEqual(pane.said, [{type: 'file', file: 'f.png'}, {type: 'paste', text: 'words'}]);
  }));

/** Panes with three agents, each with a socket of its own that keeps what it was sent. */
async function three(page: Page) {
  const panes = new Map<string, {said: unknown[]; isOpen: boolean}>();
  await page.routeWebSocket(/\/board\/pane\?/, (socket: WebSocketRoute) => {
    const name = new URL(socket.url()).searchParams.get('agent')!.split('/').at(-1)!;
    const pane = {said: [] as unknown[], isOpen: true};
    panes.set(name, pane);
    socket.onMessage(said => void pane.said.push(JSON.parse(String(said))));
    socket.onClose(() => void (pane.isOpen = false));
    socket.send(frame(80, 24));
  });
  await page.reload();
  await page.evaluate(() => void (location.hash = 'panes/coordinator'));
  return panes;
}

const split = (page: Page, name: string) => page.locator('[data-talk]').getByRole('group', {name});
const focusedSplit = (page: Page) => page.locator('[data-talk] [data-focused]').getAttribute('aria-label');
/** The terminal of `name` has the focus and takes typing. */
const typing = (page: Page, name: string) =>
  page.waitForFunction(name => {
    const at = document.activeElement?.closest('[data-split]');
    return document.activeElement?.tagName === 'TEXTAREA' && at?.getAttribute('aria-label') === name && at.hasAttribute('data-focused') && !at.textContent!.includes('Connecting');
  }, name);

async function withThree(run: () => Promise<void>) {
  const lead = (name: string) => ({...seat, agent: `agent:studio/acme/${name}`, role: 'domain-lead'});
  panes = [seat, lead('a-lead'), lead('b-lead')];
  try {
    await run();
  } finally {
    panes = [seat];
  }
}

test('each split types only into its own pane, and no split resizes one', () =>
  withThree(() =>
    hub.open('#tab=kanban&token=good', DESK, async page => {
      const sockets = await three(page);
      await page.getByRole('link', {name: /b-lead/}).waitFor();
      await page.locator('[data-pane]').click();
      await page.keyboard.press('Alt+d');
      await typing(page, 'a-lead');
      await page.keyboard.type('a');
      await page.keyboard.press('Alt+Shift+D');
      await typing(page, 'b-lead');
      await page.keyboard.type('b');
      // Typed at once: nothing is waited for between the chord and the letter.
      await page.keyboard.press('Alt+]');
      await page.keyboard.type('c');
      await page.keyboard.press('Alt+[');
      await page.keyboard.type('d');
      await typing(page, 'b-lead');
      // A click moves the address with the typing.
      await split(page, 'a-lead').locator('[data-pane]').click();
      await typing(page, 'a-lead');
      await page.keyboard.type('e');
      // A tab already on the screen takes no second pane.
      await page.getByRole('navigation', {name: 'Agents'}).getByRole('link', {name: /Coordinator/}).click();
      await page.waitForFunction(() => document.querySelector('[data-talk] [data-focused]')?.getAttribute('aria-label') === 'Coordinator');
      assert.equal(await page.locator('[data-talk] [data-split]').count(), 3);
      // The address moves with no click, as Back or a link does: the typing goes with it.
      await split(page, 'a-lead').locator('[data-pane]').click();
      await typing(page, 'a-lead');
      await page.evaluate(() => void (location.hash = 'panes/coordinator'));
      await typing(page, 'Coordinator');
      await page.keyboard.type('f');

      const text = (name: string) => sockets.get(name)!.said;
      const typed = (letters: string) => [...letters].map(letter => ({type: 'text', text: letter}));
      await arrived(text('coordinator'), 2);
      assert.deepEqual(text('coordinator'), typed('cf'));
      assert.deepEqual(text('a-lead'), typed('ae'));
      assert.deepEqual(text('b-lead'), typed('bd'));

      // The divider takes the arrows, and tells no pane anything.
      const width = async () => (await split(page, 'Coordinator').boundingBox())!.height;
      const before = await width();
      await page.getByRole('separator', {name: 'Resize the split'}).first().focus();
      for (let i = 0; i < 5; i++) await page.keyboard.press('ArrowDown');
      assert.ok((await width()) > before, 'the pane grew');
      assert.equal([...sockets.values()].flatMap(s => s.said).length, 6);

      // Closing an unfocused one leaves the focus where it is.
      await split(page, 'b-lead').getByRole('button', {name: 'Close b-lead'}).click();
      await typing(page, 'Coordinator');
      await split(page, 'b-lead').waitFor({state: 'detached'});
      assert.equal(sockets.get('b-lead')!.isOpen, false);
      await page.keyboard.press('Alt+w');
      await split(page, 'Coordinator').waitFor({state: 'detached'});
      await page.locator('[data-talk] [data-split$="a-lead"][data-focused]').waitFor();
      assert.equal(await page.locator('[data-talk] [data-split]').count(), 1);
      // One pane has no heading of its own: its tab names it.
      assert.equal(await page.locator('[data-talk] [data-split] h2').count(), 0);
      // The last pane stays.
      await page.keyboard.press('Alt+w');
      await page.waitForTimeout(200);
      assert.equal(await page.locator('[data-talk] [data-split]').count(), 1);
    }),
  ));

test('a split is kept while another tab is shown, and below 900 px there is none', () =>
  withThree(() =>
    hub.open('#tab=kanban&token=good', DESK, async page => {
      await three(page);
      await page.getByRole('link', {name: /b-lead/}).waitFor();
      await page.getByRole('button', {name: 'Split right'}).click();
      await typing(page, 'a-lead');
      const tops = await page.locator('[data-talk] [data-split]').evaluateAll(all => all.map(node => node.getBoundingClientRect().top));
      assert.equal(tops[0], tops[1], 'side by side');
      await page.evaluate(() => void (location.hash = 'kanban'));
      await page.locator('[data-talk]').waitFor({state: 'detached'});
      await page.evaluate(() => void (location.hash = 'panes/coordinator'));
      await split(page, 'a-lead').waitFor();
      assert.equal(await focusedSplit(page), 'Coordinator');
      await page.setViewportSize({width: 899, height: 900});
      await page.waitForFunction(() => document.querySelectorAll('[data-talk] [data-split]').length === 1);
      for (const name of ['Split right', 'Split down']) assert.equal(await page.getByRole('button', {name}).count(), 0, name);
      await page.setViewportSize({width: 1440, height: 900});
      await split(page, 'a-lead').waitFor();
    }),
  ));

/** A screen with text in its upper rows and the cursor on row `at`, as an agent early in its work draws one. */
const upper = (cols: number, rows: number, at: number) => {
  const screen = `\x1b[2J\x1b[${at};1Hinput line on row ${at}`;
  return JSON.stringify({type: 'terminal.frame', width: cols, height: rows, bytes: Buffer.from(screen).toString('base64')});
};

test('a pane lower than its terminal keeps the cursor’s row in sight, and follows it', () =>
  hub.open('#tab=kanban&token=good', {viewport: {width: 1440, height: 500}}, async page => {
    const pane = await live(page);
    await shows(page, count => count === 30);
    const inView = (text: string) =>
      page.waitForFunction(text => {
        const host = document.querySelector('[data-pane]')!;
        const view = host.parentElement!.getBoundingClientRect();
        const row = [...host.querySelectorAll('.xterm-rows > div')].find(node => node.textContent!.includes(text))?.getBoundingClientRect();
        return !!row && row.top >= view.top - 1 && row.bottom <= view.bottom + 1;
      }, text);
    for (const at of [4, 55, 2]) {
      pane.send(upper(80, 60, at));
      await inView(`input line on row ${at}`);
    }
    assert.ok(await page.locator('[data-pane]').evaluate(host => host.parentElement!.scrollHeight > host.parentElement!.clientHeight), 'the terminal is taller than its view');
  }));

test('a split has one frame and one row above each terminal', () =>
  withThree(() =>
    hub.open('#tab=kanban&token=good', DESK, async page => {
      await three(page);
      await page.getByRole('link', {name: /b-lead/}).waitFor();
      await page.locator('[data-pane]').click();
      await page.keyboard.press('Alt+Shift+D');
      await typing(page, 'a-lead');
      const seen = await page.locator('[data-talk] [data-split]').evaluateAll(all =>
        all.map(split => {
          const terminal = split.querySelector('[data-pane]')!.parentElement!;
          return {outline: getComputedStyle(terminal).outlineStyle, above: terminal.getBoundingClientRect().top - split.getBoundingClientRect().top};
        }),
      );
      for (const {outline, above} of seen) {
        assert.equal(outline, 'none');
        assert.ok(above <= 48, `${above} px above the terminal`);
      }
      await split(page, 'a-lead').getByRole('button', {name: 'Fit to this screen'}).hover();
      await page.getByText('Fitting also changes the pane’s size on the machine.').waitFor();
    }),
  ));

test('two and three panes share the room evenly, after a turn and in a window made wider', () =>
  withThree(() =>
    hub.open('#tab=kanban&token=good', DESK, async page => {
      await three(page);
      await page.getByRole('link', {name: /b-lead/}).waitFor();
      await page.locator('[data-pane]').click();
      const even = async (count: number, side: 'width' | 'height', when: string) => {
        let sizes: number[] = [];
        for (const until = Date.now() + 3000; Date.now() < until; await page.waitForTimeout(50)) {
          sizes = await page.locator('[data-talk] [data-split]').evaluateAll((all, side) => all.map(node => Math.round(node.getBoundingClientRect()[side as 'width'])), side);
          if (sizes.length === count && Math.max(...sizes) - Math.min(...sizes) <= 4) return;
        }
        assert.fail(`${when}: ${sizes.join(', ')} px`);
      };
      await page.keyboard.press('Alt+d');
      await typing(page, 'a-lead');
      await even(2, 'width', 'two side by side');
      await page.keyboard.press('Alt+d');
      await typing(page, 'b-lead');
      await even(3, 'width', 'three side by side');
      await page.keyboard.press('Alt+w');
      await page.keyboard.press('Alt+Shift+D');
      await even(3, 'height', 'three stacked');
      await page.keyboard.press('Alt+w');
      await even(2, 'height', 'two stacked');
      // Turned from stacked: the height the panes had says nothing about the width.
      await page.keyboard.press('Alt+d');
      await even(3, 'width', 'three turned from stacked');
      await page.setViewportSize({width: 1900, height: 900});
      await even(3, 'width', 'three in a wider window');
      await page.setViewportSize({width: 1200, height: 900});
      await even(3, 'width', 'three in a narrower window');
      // A dragged pane keeps its part of a window that changes.
      await page.getByRole('separator', {name: 'Resize the split'}).first().focus();
      for (let i = 0; i < 6; i++) await page.keyboard.press('ArrowRight');
      const parts = () => page.locator('[data-talk] [data-split]').evaluateAll(all => all.map(node => node.getBoundingClientRect().width / node.parentElement!.getBoundingClientRect().width));
      const dragged = await parts();
      assert.ok(dragged[0] > dragged[1] + 0.02, `dragged: ${dragged}`);
      for (const width of [1900, 1440]) {
        await page.setViewportSize({width, height: 900});
        await page.waitForTimeout(300);
        const now = await parts();
        assert.ok(Math.abs(now[0] - dragged[0]) < 0.02, `at ${width} px: ${now} and ${dragged}`);
      }
    }),
  ));

test('in a split the attach button is in the one row, and the chips take a row only while there are files', () =>
  withThree(() =>
    hub.open('#tab=kanban&token=good', DESK, async page => {
      await three(page);
      await page.getByRole('link', {name: /b-lead/}).waitFor();
      await page.locator('[data-pane]').click();
      await page.keyboard.press('Alt+d');
      await typing(page, 'a-lead');
      const pane = split(page, 'a-lead');
      const above = () => pane.evaluate(node => node.querySelector('[data-pane]')!.parentElement!.getBoundingClientRect().top - node.getBoundingClientRect().top);
      const before = await above();
      assert.ok(before <= 48, `${before} px above the terminal`);
      await pane.getByRole('button', {name: 'Add files'}).waitFor();
      await pane.locator('input[type=file]').setInputFiles({name: 'n.txt', mimeType: 'text/plain', buffer: Buffer.alloc(11_000_000, 'a')});
      await page.getByText(/n.txt was not uploaded: a file is at most 10 MB/).first().waitFor();
      // Its tile went with the toast, and the room it took.
      assert.equal(await above(), before);
    }),
  ));

const ANDROID = {...PHONE, userAgent: 'Mozilla/5.0 (Linux; Android 15; Pixel 6) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0 Mobile Safari/537.36'};

test('on an Android touch screen an ordinary field types into the pane, and xterm has no keyboard', () =>
  hub.open('#tab=kanban&token=good', ANDROID, async page => {
    const pane = await live(page);
    await shows(page, count => count === 30);
    assert.equal(await page.locator('.xterm-helper-textarea').getAttribute('readonly'), '');
    const field = page.getByRole('textbox', {name: 'Type into the pane'});
    // Empty until it is in use, so that its words show.
    assert.equal(await field.inputValue(), '');
    await field.tap();
    await field.pressSequentially('lss');
    await field.press('Backspace');
    await field.press('Enter');
    // Emptied: a Backspace now is one DEL, and after a key of the row too.
    await field.press('Backspace');
    await page.getByRole('button', {name: 'Up', exact: true}).tap();
    assert.equal(await field.evaluate(node => node === document.activeElement), true, 'a key of the row leaves the focus');
    const sent = [...['l', 's', 's', '\x7f', '\r', '\x7f'].map(text => ({type: 'text', text})), {type: 'key', key: 'up'}];
    await arrived(pane.said, sent.length);
    assert.deepEqual(pane.said, sent);
  }));

test('a touch screen that is not Android has no field', () =>
  hub.open('#tab=kanban&token=good', PHONE, async page => {
    await live(page);
    await shows(page, count => count === 30);
    assert.equal(await page.locator('[data-pane-field]').count(), 0);
    assert.equal(await page.locator('.xterm-helper-textarea').getAttribute('readonly'), null);
  }));

test('an Enter while a word is still composed is sent, once', () =>
  hub.open('#tab=kanban&token=good', ANDROID, async page => {
    const pane = await live(page);
    await shows(page, count => count === 30);
    const field = page.getByRole('textbox', {name: 'Type into the pane'});
    await field.tap();
    const session = await page.context().newCDPSession(page);
    await session.send('Input.imeSetComposition', {text: 'status', selectionStart: 6, selectionEnd: 6});
    await arrived(pane.said, 1);
    await field.press('Enter');
    // What follows shows that the word did not come a second time.
    await field.pressSequentially('x');
    await arrived(pane.said, 3);
    assert.deepEqual(pane.said, ['status', '\r', 'x'].map(text => ({type: 'text', text})));
  }));

test('with goals a phone’s bar stands under the coordinator’s pane, and covers neither it nor what is over the keyboard', async () => {
  board = {...BOARD, goals: goalsBoard(), given: {coordinator: seat.agent, sent: []}};
  try {
    await hub.open('#tab=kanban&token=good', PHONE, async page => {
      const pane = await live(page);
      await shows(page, count => count === 30);
      pane.send(JSON.stringify({type: 'composes'}));
      const bar = page.getByRole('navigation', {name: 'Views'});
      assert.equal(await bar.getByRole('link', {name: 'Coordinator'}).getAttribute('aria-current'), 'true');
      const key = page.getByRole('button', {name: 'Esc'});
      const {y} = (await bar.boundingBox())!;
      for (const at of [key, page.getByRole('textbox', {name: 'Message to the agent'})]) {
        const box = (await at.boundingBox())!;
        assert.ok(box.y + box.height <= y, `${box.y + box.height} over ${y}`);
        await inSight(page, at, 844);
      }
      const screen = (await page.locator('[data-talk]').boundingBox())!;
      assert.ok(screen.y + screen.height <= y + 1, `${screen.y + screen.height} over ${y}`);
      const field = page.getByRole('textbox', {name: 'Message to the agent'});
      await field.tap();
      await keyboard(page, 420);
      await inSight(page, field, 420);
      await inSight(page, key, 420);
      await inSight(page, page.getByRole('button', {name: 'Back'}), 420);
    });
  } finally {
    board = BOARD;
  }
});

for (const [width, height] of [[390, 844], [1440, 900]]) {
  test(`at ${width} px an agent of another computer says where it is, and the command is copied (#2500)`, () => {
    const command = 'agent-fleet peek agent:attic/acme/coordinator';
    const far = {...seat, host: 'attic', agent: 'agent:attic/acme/coordinator', reason: 'it runs on host attic, another computer', commands: [{machine: 'attic', command}]};
    return hub.open('#tab=kanban&token=good', {viewport: {width, height}}, async page => {
      panes = [far];
      await page.context().grantPermissions(isWebKit ? ['clipboard-read'] : ['clipboard-read', 'clipboard-write']);
      await page.evaluate(() => void (location.hash = 'panes/coordinator'));
      await page.getByText(`No terminal: ${far.reason}`).waitFor();
      await page.getByRole('button', {name: /Copy/}).click();
      assert.equal(await page.evaluate(() => navigator.clipboard.readText()), command);
    }).finally(() => (panes = [seat]));
  });
}

for (const [width, options] of [[390, PHONE], [1440, DESK]] as const) {
  test(`at ${width} px a pane of another computer says where it is, is only read, and a final end stays (#2500)`, () => {
    return hub.open('#tab=kanban&token=good', options, async page => {
      panes = [{...seat, host: 'attic', agent: 'agent:attic/acme/coordinator', remote: true}];
      const said: unknown[] = [];
      let sockets = 0;
      let end = () => {};
      await page.routeWebSocket(/\/board\/pane\?/, (socket: WebSocketRoute) => {
        sockets++;
        socket.onMessage(message => said.push(JSON.parse(String(message))));
        socket.send(JSON.stringify({type: 'machine', host: 'attic', typing: false, why: 'You cannot type there yet.'}));
        socket.send(JSON.stringify({type: 'answers'}));
        socket.send(frame(80, 24));
        end = () => {
          socket.send(JSON.stringify({type: 'gone', reason: 'reading was turned off on host attic', final: true}));
          void socket.close();
        };
      });
      await page.reload();
      await page.evaluate(() => void (location.hash = 'panes/coordinator'));
      await page.getByText('On attic, another computer. Read only. You cannot type there yet.').waitFor();
      await rows(page).filter({hasText: 'row 24 of 80x24'}).waitFor();
      for (const name of ['History', 'Fit to this screen', 'Esc', 'Read', 'Send']) assert.equal(await page.getByRole('button', {name, exact: true}).count(), 0, name);
      assert.equal(await page.locator('[data-talk] textarea:not([readonly]), [data-talk] input:not([type=hidden]):not([type=file])').count(), 0);
      await page.locator('[data-pane] .xterm-screen').click();
      await page.keyboard.type('rm');
      assert.deepEqual(said.filter(one => (one as {type: string}).type !== 'probe'), []);
      end();
      await page.getByText('Reading was turned off on host attic.').waitFor();
      await page.waitForTimeout(2500);
      assert.equal(sockets, 1);
      // Said and stays, until the person asks.
      await page.getByRole('button', {name: 'Try again'}).click();
      await page.getByText('Reading was turned off on host attic.').waitFor({state: 'detached'});
      await rows(page).filter({hasText: 'row 24 of 80x24'}).waitFor();
      assert.equal(sockets, 2);
    }).finally(() => (panes = [seat]));
  });
}

const far = {...seat, host: 'attic', agent: 'agent:attic/acme/coordinator', remote: true};

/** Panes on the pane of another computer, with `screen` on it. */
async function read(page: Page, screen: string, then?: (socket: WebSocketRoute, n: number) => void) {
  panes = [far];
  let n = 0;
  await page.routeWebSocket(/\/board\/pane\?/, (socket: WebSocketRoute) => {
    socket.send(JSON.stringify({type: 'machine', host: 'attic', typing: false, why: 'You cannot type there yet.'}));
    socket.send(JSON.stringify({type: 'answers'}));
    if (++n === 1) socket.send(screen);
    then?.(socket, n);
  });
  await page.reload();
  await page.evaluate(() => void (location.hash = 'panes/coordinator'));
}

test('the screen of another computer stays while the list is asked for during a cut (#2500)', () =>
  hub.open('#tab=kanban&token=good', DESK, async page => {
    let cut = () => {};
    await read(page, frame(80, 24), (socket, n) => {
      if (n === 1)
        cut = () => {
          socket.send(JSON.stringify({type: 'gone', reason: 'the connection to host attic was lost'}));
          void socket.close();
        };
    });
    await rows(page).filter({hasText: 'row 24 of 80x24'}).waitFor();
    let lists = 0;
    page.on('request', request => void (request.url().endsWith('/board/panes') && lists++));
    cut();
    await page.getByText('Reconnecting.').waitFor();
    for (const until = Date.now() + 20_000; lists < 2; await page.waitForTimeout(200)) assert.ok(Date.now() < until, 'the list was not asked for');
    assert.equal(await rows(page).filter({hasText: 'row 24 of 80x24'}).count(), 1);
    assert.equal(await page.getByText('No terminal').count(), 0);
  }).finally(() => (panes = [seat])));

// The touch is Chromium's own protocol.
test('on a phone a wide pane of another computer is scrolled sideways by a finger (#2500)', {skip: isWebKit}, () =>
  hub.open('#tab=kanban&token=good', PHONE, async page => {
    await read(page, frame(200, 40));
    await rows(page).filter({hasText: 'row 40 of 200x40'}).waitFor();
    const box = page.locator('[data-pane]').locator('..');
    const left = () => box.evaluate(node => node.scrollLeft);
    assert.ok(await box.evaluate(node => node.scrollWidth > 2 * node.clientWidth), 'the pane is wider than the phone');
    assert.equal(await left(), 0);
    const {x, y, width} = (await box.boundingBox())!;
    const session = await page.context().newCDPSession(page);
    const touch = (type: 'touchStart' | 'touchMove' | 'touchEnd', at?: number) => session.send('Input.dispatchTouchEvent', {type, touchPoints: at === undefined ? [] : [{x: at, y: y + 100}]});
    await touch('touchStart', x + width - 40);
    for (let step = 1; step <= 10; step++) await touch('touchMove', x + width - 40 - step * 25);
    await touch('touchEnd');
    await page.waitForFunction(node => (node as Element).scrollLeft > 100, await box.elementHandle());
  }).finally(() => (panes = [seat])));

/** Panes on the pane of another computer. `isTyping` says for each socket, from 1, whether that computer takes typing. */
async function typesInto(page: Page, isTyping: (n: number) => boolean, isDrawn: (n: number) => boolean = () => true) {
  panes = [far];
  const pane = {said: [] as {type: string; n?: number}[], sockets: 0, say: (_: object) => {}, close: () => {}};
  await page.routeWebSocket(/\/board\/pane\?/, (socket: WebSocketRoute) => {
    const n = ++pane.sockets;
    pane.say = message => socket.send(JSON.stringify(message));
    pane.close = () => void socket.close();
    socket.onMessage(said => {
      const input = JSON.parse(String(said));
      if (input.type === 'probe') return pane.say({type: 'probed', n: input.n});
      pane.said.push(input);
    });
    pane.say({type: 'machine', host: 'attic', typing: false, why: 'You cannot type there yet.'});
    pane.say({type: 'answers'});
    if (isTyping(n)) {
      pane.say({type: 'machine', host: 'attic', typing: true});
      pane.say({type: 'composes'});
      pane.say({type: 'beat', at: n});
    }
    if (isDrawn(n)) socket.send(frame(80, 24));
  });
  await page.reload();
  await page.evaluate(() => void (location.hash = 'panes/coordinator'));
  await rows(page).filter({hasText: 'row 24 of 80x24'}).waitFor();
  return pane;
}

const until = async (page: Page, is: () => boolean, what: string) => {
  for (const end = Date.now() + 5000; !is(); await page.waitForTimeout(50)) assert.ok(Date.now() < end, what);
};

const TYPES = 'On attic, another computer. Typing goes there.';

for (const [width, options] of [[390, PHONE], [1440, DESK]] as const) {
  test(`at ${width} px a pane of another computer that takes typing is typed into, with no file, Fit or History (#2500)`, () =>
    hub.open('#tab=kanban&token=good', options, async page => {
      const pane = await typesInto(page, () => true);
      await page.getByText(TYPES).waitFor();
      for (const name of ['History', 'Fit to this screen', 'Read']) assert.equal(await page.getByRole('button', {name, exact: true}).count(), 0, name);
      assert.equal(await page.locator('[data-talk] input[type=file], [data-composer] input[type=file]').count(), 0);
      await page.locator('[data-pane] .xterm-screen').click();
      await page.keyboard.type('ls');
      await until(page, () => pane.said.map(one => (one as {text?: string}).text ?? '').join('') === 'ls', 'the letters');
      assert.deepEqual(pane.said.filter(one => one.type === 'text').map(one => (one as {beat?: number}).beat), pane.said.filter(one => one.type === 'text').map(() => 1), 'each says the beat');
      await page.locator('[data-pane] textarea').evaluate(node => {
        const data = new DataTransfer();
        data.setData('text/plain', 'two words');
        node.dispatchEvent(new ClipboardEvent('paste', {clipboardData: data, bubbles: true, cancelable: true}));
      });
      await until(page, () => pane.said.some(one => one.type === 'paste' && (one as {text?: string}).text === 'two words'), 'the paste');
      if (width !== 390) return;
      await page.getByRole('button', {name: 'Esc', exact: true}).click();
      await until(page, () => pane.said.some(one => (one as {text?: string}).text === '\x1b'), 'Esc');
      const field = page.getByRole('textbox', {name: 'Message to the agent'});
      await field.fill('go on');
      // A file pasted here would be a file of the hub's machine: it stays out.
      await field.evaluate(node => {
        const data = new DataTransfer();
        data.items.add(new File(['x'], 'shot.png', {type: 'image/png'}));
        node.dispatchEvent(new ClipboardEvent('paste', {clipboardData: data, bubbles: true, cancelable: true}));
      });
      await field.press('Enter');
      await page.getByRole('button', {name: 'Send', exact: true}).click();
      await until(page, () => pane.said.some(one => one.type === 'send'), 'the message');
      const sent = pane.said.find(one => one.type === 'send') as unknown as {text: string; files: string[]};
      assert.deepEqual([sent.text, sent.files], ['go on', []]);
    }).finally(() => (panes = [seat])));
}

test('typing turned off on the other computer shuts the pane at the next socket, and what was cut is not sent again (#2500)', () =>
  hub.open('#tab=kanban&token=good', DESK, async page => {
    const pane = await typesInto(page, n => n === 1);
    await page.getByText(TYPES).waitFor();
    await page.locator('[data-pane] .xterm-screen').click();
    await page.keyboard.type('rm');
    await until(page, () => pane.said.length > 0, 'the letters');
    // Never confirmed.
    pane.say({type: 'gone', reason: 'typing was turned off on host attic'});
    pane.close();
    await page.getByText(/Not confirmed as sent: rm\./).waitFor();
    const said = pane.said.length;
    await page.getByText('On attic, another computer. Read only. You cannot type there yet.').waitFor();
    await until(page, () => pane.sockets === 2, 'the next socket');
    await rows(page).filter({hasText: 'row 24 of 80x24'}).waitFor();
    await page.locator('[data-pane] .xterm-screen').click();
    await page.keyboard.type('x');
    await page.waitForTimeout(500);
    assert.equal(pane.said.length, said, 'nothing typed, and nothing sent again');
    assert.equal(await page.getByRole('textbox', {name: 'Message to the agent'}).count(), 0);
  }).finally(() => (panes = [seat])));

test('a view told typing is no more shuts at once, and still reads (#2500)', () =>
  hub.open('#tab=kanban&token=good', PHONE, async page => {
    const pane = await typesInto(page, () => true);
    await page.getByRole('button', {name: 'Esc', exact: true}).waitFor();
    pane.say({type: 'machine', host: 'attic', typing: false, why: 'Typing was turned off there.'});
    await page.getByText('On attic, another computer. Read only. Typing was turned off there.').waitFor();
    assert.equal(await page.getByRole('button', {name: 'Esc', exact: true}).count(), 0);
    assert.equal(await page.getByRole('textbox', {name: 'Message to the agent'}).count(), 0);
    await page.locator('[data-pane] .xterm-screen').click();
    await page.keyboard.type('rm');
    pane.say(JSON.parse(frame(90, 24)));
    await rows(page).filter({hasText: 'row 24 of 90x24'}).waitFor();
    assert.deepEqual(pane.said, []);
  }).finally(() => (panes = [seat])));

test('a cut line shuts the pane until a socket says it takes typing again, with its keys and draft left in place (#2500)', () =>
  hub.open('#tab=kanban&token=good', PHONE, async page => {
    const pane = await typesInto(page, () => true, n => n === 1);
    const esc = page.getByRole('button', {name: 'Esc', exact: true});
    const field = page.getByRole('textbox', {name: 'Message to the agent'});
    const send = page.getByRole('button', {name: 'Send', exact: true});
    await field.fill('half a message');
    const shut = async () => {
      assert.ok(await esc.isDisabled(), 'Esc');
      assert.ok(await send.isDisabled(), 'Send');
      assert.equal(await field.inputValue(), 'half a message');
      await page.locator('[data-pane] .xterm-screen').click();
      await page.keyboard.type('rm');
      await page.waitForTimeout(300);
      assert.equal(await page.locator('[data-unsent]').count(), 0);
      assert.deepEqual(pane.said, []);
    };
    pane.say({type: 'gone', reason: 'the connection to host attic was lost'});
    pane.close();
    await page.getByText('Reconnecting.').waitFor();
    await shut();
    // A new socket that has said it, and not drawn yet.
    await until(page, () => pane.sockets === 2, 'the next socket');
    await shut();
    pane.say(JSON.parse(frame(90, 24)));
    await rows(page).filter({hasText: 'row 24 of 90x24'}).waitFor();
    await esc.click();
    await until(page, () => pane.said.length === 1, 'Esc');
    assert.equal(await field.inputValue(), 'half a message');
  }).finally(() => (panes = [seat])));

test('a pane scrolled back in Herdr says so, until the hub says it is at its end (#2500)', () =>
  hub.open('#tab=kanban&token=good', DESK, async page => {
    const pane = await live(page);
    await shows(page, count => count === 30);
    const line = page.getByText('Scrolled back in Herdr. Typing goes to the end.');
    assert.equal(await line.count(), 0);
    pane.send(JSON.stringify({type: 'scrolled', back: true}));
    await line.waitFor();
    pane.send(JSON.stringify({type: 'scrolled', back: false}));
    await line.waitFor({state: 'detached'});
  }));
