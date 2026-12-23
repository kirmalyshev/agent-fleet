// The Panes tab in a real browser, against a fake hub whose pane socket is played here. Invented content.
import assert from 'node:assert/strict';
import {test} from 'node:test';
import type {Page, WebSocketRoute} from 'playwright';
import {BOARD} from './fixture.ts';
import {fakeHub} from './harness.ts';

const seat = {agent: 'agent:studio/acme/coordinator', role: 'root-coordinator', domain: null, host: 'studio', life: 'a', state: 'idle', reason: null};
const hub = fakeHub(path => (path === '/board' ? BOARD : path === '/board/panes' ? {panes: [seat]} : undefined));

/** A whole screen as herdr writes one for a new size: synchronized, cleared, every row placed and filled to its width. */
const frame = (cols: number, rows: number) => {
  const screen = Array.from({length: rows}, (_, row) => `\x1b[${row + 1};1H\x1b[0;39;49m${`row ${row + 1} of ${cols}x${rows}`.padEnd(cols)}`).join('');
  const bytes = Buffer.from(`\x1b[?2026h\x1b[?25l\x1b[2J${screen}\x1b[0m\x1b[${rows};12H\x1b[?25h\x1b[?2026l\x1b[${rows};12H\x1b[?25h`);
  return JSON.stringify({type: 'terminal.frame', width: cols, height: rows, bytes: bytes.toString('base64')});
};

/** The panes tab with one live pane of 223 × 30, whose size the buttons change as the hub does. A Fit gives it
 * fewer columns and more rows, where xterm shifts the screen. */
async function live(page: Page) {
  await page.routeWebSocket(/\/board\/pane\?/, (socket: WebSocketRoute) => {
    socket.onMessage(said => {
      const input = JSON.parse(String(said));
      if (input.type !== 'fit' && input.type !== 'release') return;
      socket.send(JSON.stringify({type: 'fit', on: input.type === 'fit'}));
      socket.send(input.type === 'fit' ? frame(input.cols, input.rows) : frame(223, 30));
    });
    socket.send(frame(223, 30));
  });
  // The route reaches only a page loaded after it, so the test starts on another tab.
  await page.reload();
  await page.evaluate(() => void (location.hash = 'panes'));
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
