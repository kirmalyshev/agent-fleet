// A pane whose network went silent (#1855), in a real browser against a fake hub whose pane socket is
// played here. Invented content. The same with a real hub and a real proxy: panes.tmux.browser.test.ts.
import assert from 'node:assert/strict';
import {test} from 'node:test';
import type {Page, WebSocketRoute} from 'playwright';
import {BOARD} from './fixture.ts';
import {arrived} from './fakeHub.ts';
import {fakeHub} from './harness.ts';

const seat = {agent: 'agent:studio/acme/coordinator', role: 'root-coordinator', domain: null, host: 'studio', life: 'a', state: 'idle', reason: null};
const hub = fakeHub(path => (path === '/board' ? BOARD : path === '/board/panes' ? {panes: [seat]} : undefined));

const DESK = {viewport: {width: 1280, height: 900}};
const PHONE = {viewport: {width: 390, height: 844}, hasTouch: true, isMobile: true};

const frame = (words: string) =>
  JSON.stringify({type: 'terminal.frame', width: 80, height: 24, bytes: Buffer.from(`\x1b[1;1H\x1b[2K${words}`).toString('base64')});

/** The panes with a socket played here: each one's messages, and `isSilent` for a network gone under it. */
async function open(page: Page, {answers}: {answers: boolean}) {
  const sockets: {said: {type: string; n?: number; text?: string}[]; isSilent: boolean}[] = [];
  await page.routeWebSocket(/\/board\/pane\?/, (route: WebSocketRoute) => {
    const socket = {said: [] as (typeof sockets)[number]['said'], isSilent: false};
    sockets.push(socket);
    route.onMessage(data => {
      const message = JSON.parse(String(data));
      socket.said.push(message);
      if (socket.isSilent || !answers) return;
      if (message.type === 'probe') route.send(JSON.stringify({type: 'probed', n: message.n}));
      else if (message.n) route.send(JSON.stringify({type: 'typed', n: message.n}));
    });
    if (answers) route.send(JSON.stringify({type: 'answers'}));
    route.send(frame(`screen ${sockets.length}`));
  });
  await page.reload();
  await page.evaluate(() => void (location.hash = 'panes/coordinator'));
  await page.getByText('screen 1').waitFor();
  return sockets;
}

/** The page is put away, or comes back. */
const seen = (page: Page, state: 'hidden' | 'visible') =>
  page.evaluate(state => {
    Object.defineProperty(document, 'visibilityState', {configurable: true, get: () => state});
    document.dispatchEvent(new Event('visibilitychange'));
  }, state);

const notice = (page: Page) => page.locator('[data-unsent]');
const typing = async (page: Page) => {
  await page.locator('[data-pane]').click();
  await page.getByText('Typing goes to this pane').or(page.getByRole('button', {name: 'Esc'})).first().waitFor();
};

for (const event of ['visibilitychange', 'pageshow', 'online']) {
  test(`after ${event} a silent socket is replaced and the screen drawn again`, () =>
    hub.open('#tab=kanban&token=good', DESK, async page => {
      const sockets = await open(page, {answers: true});
      sockets[0].isSilent = true;
      if (event === 'visibilitychange') {
        await seen(page, 'hidden');
        await seen(page, 'visible');
      } else await page.evaluate(event => void window.dispatchEvent(new Event(event)), event);
      await arrived(sockets[0].said, 1);
      assert.equal(sockets[0].said[0].type, 'probe');
      await page.getByText('screen 2').waitFor();
      assert.equal(sockets.length, 2);
      assert.equal(await notice(page).count(), 0, 'nothing was typed');
    }));
}

test('typed, pasted and a phone key into a silent socket are said unsent and not sent again', () =>
  hub.open('#tab=kanban&token=good', PHONE, async page => {
    const sockets = await open(page, {answers: true});
    await typing(page);
    await page.keyboard.type('ok');
    await arrived(sockets[0].said, 2);
    sockets[0].isSilent = true;
    await page.keyboard.type('hi');
    await page.locator('[data-pane] textarea').evaluate(area => {
      const data = new DataTransfer();
      data.setData('text/plain', 'words');
      area.dispatchEvent(new ClipboardEvent('paste', {clipboardData: data, bubbles: true, cancelable: true}));
    });
    await page.getByRole('button', {name: 'Esc'}).tap();
    await notice(page).getByText('Not confirmed as sent: hi[pasted: words][Esc].').waitFor();
    await page.getByText('screen 2').waitFor();
    await typing(page);
    await page.keyboard.type('z');
    await arrived(sockets[1].said, 1);
    await page.waitForTimeout(300);
    assert.deepEqual(sockets[1].said.map(m => m.text), ['z']);
    await notice(page).getByRole('button', {name: 'Dismiss'}).click();
    await notice(page).waitFor({state: 'detached'});
  }));

test('with a hub that does not say it answers, the page does as before', () =>
  hub.open('#tab=kanban&token=good', DESK, async page => {
    const sockets = await open(page, {answers: false});
    await typing(page);
    await page.keyboard.type('a');
    await page.evaluate(() => void window.dispatchEvent(new Event('online')));
    await page.clock.runFor(60_000);
    assert.deepEqual(sockets[0].said, [{type: 'text', text: 'a'}]);
    assert.equal(sockets.length, 1);
    assert.equal(await notice(page).count(), 0);
  }));
