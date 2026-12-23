// The Talk tab's terminal in a real browser, against a fake hub whose pane socket is played here. Invented content.
import assert from 'node:assert/strict';
import {test} from 'node:test';
import type {Locator, Page, WebSocketRoute} from 'playwright';
import {BOARD} from './fixture.ts';
import {fakeHub} from './harness.ts';

const seat = {agent: 'agent:studio/acme/coordinator', role: 'root-coordinator', domain: null, host: 'studio', life: 'a', state: 'idle', reason: null};
const hub = fakeHub(path => (path === '/board' ? BOARD : path === '/board/panes' ? {panes: [seat]} : undefined));

const HISTORY = Array.from({length: 200}, (_, line) => `history line ${line + 1}`).join('\n');
const PHONE = {viewport: {width: 390, height: 844}, hasTouch: true, isMobile: true};
const DESK = {viewport: {width: 1440, height: 900}};

/** A whole screen as herdr writes one for a new size: synchronized, cleared, every row placed and filled to its width. */
const frame = (cols: number, rows: number) => {
  const screen = Array.from({length: rows}, (_, row) => `\x1b[${row + 1};1H\x1b[0;39;49m${`row ${row + 1} of ${cols}x${rows}`.padEnd(cols)}`).join('');
  const bytes = Buffer.from(`\x1b[?2026h\x1b[?25l\x1b[2J${screen}\x1b[0m\x1b[${rows};12H\x1b[?25h\x1b[?2026l\x1b[${rows};12H\x1b[?25h`);
  return JSON.stringify({type: 'terminal.frame', width: cols, height: rows, bytes: bytes.toString('base64')});
};

/** Talk, on the coordinator, with one live pane of 223 × 30, whose size the buttons change as the hub does. A Fit gives it
 * fewer columns and more rows, where xterm shifts the screen. */
async function live(page: Page) {
  const pane = {said: [] as unknown[], send: (_: string) => {}, close: () => {}};
  await page.routeWebSocket(/\/board\/pane\?/, (socket: WebSocketRoute) => {
    pane.send = message => socket.send(message);
    pane.close = () => void socket.close();
    socket.onMessage(said => {
      const input = JSON.parse(String(said));
      pane.said.push(input);
      if (input.type === 'history') socket.send(JSON.stringify({type: 'history', text: HISTORY}));
      if (input.type !== 'fit' && input.type !== 'release') return;
      socket.send(JSON.stringify({type: 'fit', on: input.type === 'fit'}));
      socket.send(input.type === 'fit' ? frame(input.cols, input.rows) : frame(223, 30));
    });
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
      await page.getByRole('button', {name: 'Release size'}).click();
      await shows(page, count => count === 30);
    }));
}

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
    assert.deepEqual(pane.said, sent);
    // The keyboard's own say the same, after a Fit too: the reset there takes no mode herdr had sent.
    await page.getByRole('button', {name: 'Fit to this screen'}).tap();
    await shows(page, count => count > 30);
    await page.locator('[data-pane]').tap();
    pane.said.length = 0;
    for (const key of ['Escape', 'Control+c', 'Tab', 'ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight']) await page.keyboard.press(key);
    assert.deepEqual(pane.said, sent);
    // The input line, the pane's last row, and the keys under it are on the screen.
    assert.ok((await rows(page).last().boundingBox())!.y < 844);
    const key = (await page.getByRole('button', {name: 'Esc'}).boundingBox())!;
    assert.ok(key.y + key.height <= 844, `the key row ends at ${key.y + key.height}`);
  }));

test('a screen without touch has no key row, and keeps the hint', () =>
  hub.open('#tab=kanban&token=good', DESK, async page => {
    await live(page);
    await shows(page, count => count === 30);
    assert.equal(await page.getByRole('button', {name: 'Esc'}).count(), 0);
    await page.getByRole('button', {name: 'Keys'}).click();
    await page.getByText('an Orca pane has no terminal yet').waitFor();
    await page.getByText('Fitting also changes').waitFor();
    // The menu is folded here: no room for the words beside the dot.
    assert.equal(await page.getByText(/^Live · /).count(), 0);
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
    await page.waitForFunction(() => getComputedStyle(document.querySelector('[data-pane]')!.parentElement!).backgroundColor === 'rgb(22, 22, 26)');
    assert.equal(await back(), 'rgb(22, 22, 26)');
  }));

test('a phone opens Talk on the list, and a row opens that agent without the bar', () =>
  hub.open('#tab=panes&token=good', PHONE, async page => {
    await page.routeWebSocket(/\/board\/pane\?/, () => {});
    await page.getByRole('heading', {name: 'Talk'}).waitFor();
    await page.getByRole('button', {name: /^Coordinator/}).click();
    await page.getByRole('button', {name: 'Back'}).waitFor();
    assert.equal(await page.getByRole('link', {name: /^Agents/}).count(), 0);
    await page.getByRole('button', {name: 'Back'}).click();
    await page.getByRole('link', {name: /^Agents/}).waitFor();
  }));
