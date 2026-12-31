// A pane whose network went silent (#1855), in a real browser against a fake hub whose pane socket is
// played here. Invented content. The same with a real hub and a real proxy: panes.tmux.browser.test.ts.
import assert from 'node:assert/strict';
import {test} from 'node:test';
import type {Page, WebSocketRoute} from 'playwright';
import {BOARD} from './fixture.ts';
import {arrived} from './fakeHub.ts';
import {fakeHub} from './harness.ts';

const seat = {agent: 'agent:studio/acme/coordinator', role: 'root-coordinator', domain: null, host: 'studio', life: 'a', state: 'idle', reason: null};
let seats: object[] = [seat];
/** `other`: another agent is there than the page was opened for. */
let lives: {other?: boolean} = {};
const hub = fakeHub(path => (path === '/board' ? BOARD : path === '/board/panes' ? {panes: seats} : undefined));

const DESK = {viewport: {width: 1280, height: 900}};
const PHONE = {viewport: {width: 390, height: 844}, hasTouch: true, isMobile: true};

const frame = (words: string) =>
  JSON.stringify({type: 'terminal.frame', width: 80, height: 24, bytes: Buffer.from(`\x1b[1;1H\x1b[2K${words}`).toString('base64')});

/** The panes with a socket played here: each one's messages, and `isSilent` for a network gone under it. */
async function open(page: Page, {answers, remembers = false, isFar = false}: {answers: boolean; remembers?: boolean; isFar?: boolean}) {
  const sockets: {said: {type: string; n?: number; text?: string}[]; isSilent: boolean; end: () => void; url: string}[] = [];
  await page.routeWebSocket(/\/board\/pane\?/, (route: WebSocketRoute) => {
    const socket = {said: [] as (typeof sockets)[number]['said'], isSilent: false, end: () => void route.close(), url: route.url()};
    sockets.push(socket);
    if (lives.other) {
      route.send(JSON.stringify({type: 'gone', reason: 'the agent was replaced', final: true}));
      return void route.close();
    }
    route.onMessage(data => {
      const message = JSON.parse(String(data));
      socket.said.push(message);
      if (socket.isSilent || !answers) return;
      if (message.type === 'name') route.send(JSON.stringify({type: 'named', on: true, known: sockets.length > 1}));
      else if (message.type === 'probe') route.send(JSON.stringify({type: 'probed', n: message.n}));
      else if (message.n) route.send(JSON.stringify({type: 'typed', n: message.n}));
    });
    if (isFar) route.send(JSON.stringify({type: 'machine', host: 'attic', typing: false, why: 'Not yet.'}));
    if (answers) route.send(JSON.stringify({type: 'answers'}));
    if (isFar) route.send(JSON.stringify({type: 'machine', host: 'attic', typing: true}));
    if (remembers) for (const said of [{type: 'remembers'}, {type: 'beat', at: 5000}]) route.send(JSON.stringify(said));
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

const letters = (socket: {said: {type: string; text?: string}[]}) => socket.said.filter(m => m.type === 'text').map(m => m.text).join('');

for (const isFar of [false, true])
  test(`what is typed while the line ${isFar ? 'to another computer ' : ''}is cut goes over the next socket, with today's words meanwhile (#2879)`, () => {
    if (isFar) seats = [{...seat, host: 'attic', remote: true}];
    return hub
      .open('#tab=kanban&token=good', DESK, async page => {
        const sockets = await open(page, {answers: true, remembers: true, isFar});
        await typing(page);
        await page.keyboard.type('ab');
        await arrived(sockets[0].said, 3);
        sockets[0].isSilent = true;
        await page.keyboard.type('c');
        await arrived(sockets[0].said, 4);
        sockets[0].end();
        await page.getByText('Connection lost. Reconnecting.').waitFor();
        await page.keyboard.type('de');
        await page.getByText('screen 2').waitFor();
        await arrived(sockets[1].said, 4);
        assert.equal(letters(sockets[1]), 'cde');
        assert.equal(await notice(page).count(), 0);
      })
      .finally(() => void (seats = [seat]));
  });

for (const isFar of [false, true])
  test(`what was kept for an agent that was replaced ${isFar ? 'on another computer ' : ''}is named, also under the next one's terminal (#2879)`, () => {
    const now = isFar ? {...seat, host: 'attic', remote: true} : seat;
    seats = [now];
    return hub
      .open('#tab=kanban&token=good', DESK, async page => {
        const sockets = await open(page, {answers: true, remembers: true, isFar});
        await typing(page);
        lives = {other: true};
        sockets[0].end();
        await page.getByText('Connection lost. Reconnecting.').waitFor();
        await page.keyboard.type('rm');
        await notice(page).getByText('Not confirmed as sent: rm.').waitFor();
        assert.equal(letters(sockets[1]), '');
        lives = {};
        seats = [{...now, life: 'b'}];
        await page.getByText('screen 3').waitFor({timeout: 20_000});
        assert.match(sockets[2].url, /life=b$/);
        await notice(page).getByText('Not confirmed as sent: rm.').waitFor();
        assert.equal(letters(sockets[2]), '');
      })
      .finally(() => void ([seats, lives] = [[seat], {}]));
  });

test('a terminal made anew as the page turns light goes on with what was typed (#2879)', () =>
  hub.open('#tab=kanban&token=good', {...DESK, colorScheme: 'dark'}, async page => {
    const sockets = await open(page, {answers: true, remembers: true});
    await typing(page);
    sockets[0].isSilent = true;
    await page.keyboard.type('ab');
    await arrived(sockets[0].said, 3);
    await page.emulateMedia({colorScheme: 'light'});
    await page.getByText('screen 2').waitFor();
    await arrived(sockets[1].said, 3);
    assert.equal(letters(sockets[1]), 'ab');
    assert.equal(sockets[1].said[0].type, 'name');
    assert.equal(await notice(page).count(), 0);
  }));

test('what is kept for 60 s is said unsent, and never typed (#2879)', () =>
  hub.open('#tab=kanban&token=good', DESK, async page => {
    const sockets = await open(page, {answers: true, remembers: true});
    await typing(page);
    await seen(page, 'hidden');
    sockets[0].end();
    await page.getByText('Connection lost. Reconnecting.').waitFor();
    await page.keyboard.type('rm');
    await page.waitForTimeout(100);
    assert.equal(await notice(page).count(), 0);
    await page.clock.runFor(60_000);
    await notice(page).getByText('Not confirmed as sent: rm. Check the pane before you type it again.').waitFor();
    await seen(page, 'visible');
    await page.getByText('screen 2').waitFor();
    await page.waitForTimeout(300);
    assert.equal(letters(sockets[1]), '');
  }));

test('in a split where both agents are replaced in one step each next terminal names its own (#2879)', () => {
  const lead = {...seat, agent: 'agent:studio/acme/lead', role: 'domain-lead'};
  seats = [seat, lead];
  return hub
    .open('#tab=kanban&token=good', DESK, async page => {
      const live: Record<string, {end: () => void}> = {};
      await page.routeWebSocket(/\/board\/pane\?/, route => {
        const query = new URL(route.url()).searchParams;
        const [name, life] = [query.get('agent')!.split('/').pop()!, query.get('life')!];
        // One try for each life is drawn, and then nobody answers until the next life is there.
        if (live[`${name} ${life}`]) return;
        live[`${name} ${life}`] = {end: () => void route.close()};
        route.onMessage(data => {
          const message = JSON.parse(String(data));
          if (message.type === 'name') route.send(JSON.stringify({type: 'named', on: true, known: false}));
          else if (message.n) route.send(JSON.stringify({type: 'typed', n: message.n}));
        });
        for (const said of [{type: 'answers'}, {type: 'remembers'}, {type: 'beat', at: 5000}]) route.send(JSON.stringify(said));
        route.send(frame(`${name} of ${life}`));
      });
      await page.reload();
      await page.evaluate(() => void (location.hash = 'panes/coordinator'));
      const pane = (name: string) => page.locator(`[data-split$="${name}"]`);
      await page.getByText('coordinator of a').waitFor();
      await page.locator('[data-pane]').click();
      await page.keyboard.press('Alt+d');
      await pane('lead').getByText('lead of a').waitFor();
      for (const name of ['coordinator', 'lead']) {
        await pane(name).locator('[data-pane]').click();
        live[`${name} a`].end();
        await pane(name).getByText('Connection lost. Reconnecting.').or(pane(name).getByText('Connecting.')).first().waitFor();
        await page.keyboard.type(`for ${name}`);
      }
      seats = [{...seat, life: 'b'}, {...lead, life: 'b'}];
      for (const name of ['coordinator', 'lead']) {
        await pane(name).getByText(`${name} of b`).waitFor({timeout: 20_000});
        await pane(name).locator('[data-unsent]').getByText(`Not confirmed as sent: for ${name}.`).waitFor();
      }
    })
    .finally(() => void (seats = [seat]));
});
