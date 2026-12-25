// TEMPORARY, removed before the merge: the pictures of the PR. Invented content.
import {test} from 'node:test';
import type {WebSocketRoute} from 'playwright';
import {BOARD} from './fixture.ts';
import {fakeHub} from './harness.ts';

const seat = {agent: 'agent:studio/acme/coordinator', role: 'root-coordinator', domain: null, host: 'studio', life: 'a', state: 'idle', reason: null};
const hub = fakeHub(path => (path === '/board' ? BOARD : path === '/board/panes' ? {panes: [seat]} : undefined));
const UA = 'Mozilla/5.0 (Linux; Android 15; Pixel 6) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0 Mobile Safari/537.36';
const lines = ['$ git status', 'On branch demo', 'nothing to commit, working tree clean', '$ '];
const bytes = Buffer.from(`\x1b[2J${lines.map((line, i) => `\x1b[${i + 1};1H${line}`).join('')}`).toString('base64');

for (const [width, height] of [[390, 844], [1440, 900]]) {
  test(`${width}`, () =>
    hub.open('#tab=kanban&token=good', {viewport: {width, height}, hasTouch: true, isMobile: width < 500, userAgent: UA}, async page => {
      await page.routeWebSocket(/\/board\/pane\?/, (socket: WebSocketRoute) => {
        socket.onMessage(said => {
          const input = JSON.parse(String(said));
          if (input.type === 'probe') socket.send(JSON.stringify({type: 'probed', n: input.n}));
          if (input.type === 'history') socket.send(JSON.stringify({type: 'history', text: lines.join('\n')}));
        });
        socket.send(JSON.stringify({type: 'answers'}));
        socket.send(JSON.stringify({type: 'composes'}));
        socket.send(JSON.stringify({type: 'terminal.frame', width: 60, height: 20, bytes}));
      });
      await page.reload();
      await page.evaluate(() => void (location.hash = 'panes/coordinator'));
      await page.getByText('git status').first().waitFor({state: 'attached'});
      const screen = page.getByRole('button', {name: 'Screen', exact: true});
      if (await screen.count()) await screen.tap();
      await page.locator('[data-pane] .xterm-rows').first().waitFor();
      await page.waitForTimeout(500);
      await page.screenshot({path: `../pictures/${process.env.PICTURE}-${width}.png`});
    }));
}
