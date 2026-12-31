// "Connect a phone" (#3175) as the operator meets it.
import assert from 'node:assert/strict';
import {test} from 'node:test';
import type {Page} from 'playwright';
import {BOARD} from './fixture.ts';
import {fakeHub, overflow} from './harness.ts';

const DESK = {viewport: {width: 1440, height: 900}};
const hub = fakeHub(path => (path === '/board' ? {...BOARD, inbox: []} : undefined));
const LINK = `agentfleet://pair?v=1&a=192.0.2.10:7443&k=${'3f'.repeat(32)}&c=${'a7'.repeat(16)}&name=workshop`;
const ROWS = Array.from({length: 21}, (_, y) => (y % 2 ? '10'.repeat(11) : '01'.repeat(11)).slice(0, 21));
const OLD = {name: 'old tablet', paired_at: '2026-01-01T00:00:00Z'};

/** `held` keeps a read of the phones waiting. */
type Phones = {devices: {name: string; paired_at: string}[]; pair: {status: number; json: unknown}; off: number; asked: string[]; answered: number; held?: Promise<void>};

/** Answers the hub's three phone addresses, and counts the codes asked for. */
async function phones(page: Page): Promise<Phones> {
  const hub: Phones = {devices: [OLD], pair: {status: 200, json: {link: LINK, minutes: 10, qr: ROWS}}, off: 0, asked: [], answered: 0};
  await page.route('**/phones/**', async route => {
    const path = new URL(route.request().url()).pathname;
    hub.asked.push(path);
    if (path === '/phones/pair') return route.fulfill(hub.pair);
    await hub.held;
    await route.fulfill(hub.off ? {status: hub.off, json: {error: 'no'}} : {json: {devices: hub.devices}});
    hub.answered += 1;
  });
  return hub;
}
const dialog = (page: Page) => page.getByRole('dialog', {name: 'Connect a phone'});
const press = (page: Page) => page.getByText('Connect a phone', {exact: true}).first().click();
const code = (page: Page) => dialog(page).getByRole('img', {name: 'QR code that pairs one phone'});
const codes = (hub: Phones) => hub.asked.filter(path => path === '/phones/pair').length;

test('a press shows the code, the time left, the link and who can type; no code is made before it', () =>
  hub.open('#tab=inbox&token=good', DESK, async page => {
    const made = await phones(page);
    await page.getByText('Connect a phone').first().waitFor();
    await page.clock.runFor(5000);
    assert.deepEqual(made.asked, []);
    await press(page);
    await code(page).waitFor();
    await dialog(page).getByText('10 minutes left, for one phone').waitFor();
    await dialog(page).getByText(LINK).waitFor();
    await dialog(page).getByText('Whoever scans this code can type into the terminals on the hub’s machine.').waitFor();
    assert.equal(codes(made), 1);
    assert.deepEqual(await overflow(page), []);
    // Nowhere but on the screen.
    assert.equal(await page.evaluate(link => JSON.stringify([{...localStorage}, {...sessionStorage}, location.href]).includes(link.slice(-60)), LINK), false);
  }));

test('the phone that takes the code is named and the code goes away', () =>
  hub.open('#tab=inbox&token=good', DESK, async page => {
    const made = await phones(page);
    await press(page);
    await code(page).waitFor();
    made.devices = [OLD, {name: 'pocket phone', paired_at: '2026-02-01T00:00:00Z'}];
    await page.clock.runFor(2500);
    await dialog(page).getByText('“pocket phone” is paired.').waitFor();
    assert.equal(await code(page).count(), 0);
    assert.equal(await dialog(page).getByText(LINK).count(), 0);
  }));

test('a dialog closed before the phones are read makes no code', () =>
  hub.open('#tab=inbox&token=good', DESK, async page => {
    const made = await phones(page);
    let release = () => {};
    made.held = new Promise<void>(done => (release = done));
    await press(page);
    await dialog(page).getByRole('button', {name: /Close/}).click();
    await dialog(page).waitFor({state: 'hidden'});
    const read = page.waitForResponse('**/phones/devices');
    release();
    await read;
    await page.waitForTimeout(300);
    assert.equal(codes(made), 0);
  }));

test('a phone that took the code in its last seconds is still named', () =>
  hub.open('#tab=inbox&token=good', DESK, async page => {
    const made = await phones(page);
    // Over at an odd second, between two of the reads made every two.
    made.pair = {status: 200, json: {link: LINK, minutes: 0.75, qr: ROWS}};
    await page.getByText('Connect a phone').first().waitFor();
    // From here the page's time moves by the test alone.
    await page.clock.pauseAt((await page.evaluate(() => Date.now())) + 1000);
    await press(page);
    await code(page).waitFor();
    await page.clock.runFor(44_500);
    // The read before the press and one every two seconds: none is left on its way to see the phone.
    for (let i = 0; made.answered < 23 && i < 200; i++) await page.waitForTimeout(50);
    assert.equal(made.answered, 23);
    made.devices = [OLD, {name: 'pocket phone', paired_at: '2026-02-01T00:00:00Z'}];
    await page.clock.runFor(500);
    await dialog(page).getByText('“pocket phone” is paired.').waitFor();
  }));

test('a code whose time is over goes away, and a new one is one press', () =>
  hub.open('#tab=inbox&token=good', DESK, async page => {
    const made = await phones(page);
    await press(page);
    await code(page).waitFor();
    await page.clock.fastForward(10 * 60_000);
    await dialog(page).getByText('The code’s time is over.').waitFor();
    assert.equal(await code(page).count(), 0);
    assert.equal(codes(made), 1);
    await dialog(page).getByRole('button', {name: 'New one'}).click();
    await code(page).waitFor();
    assert.equal(codes(made), 2);
  }));

for (const [what, set, said, expected] of [
  ['a hub that listens for no phones says what to set', (p: Phones) => (p.off = 409), 'This hub does not listen for phones', /status of 409/],
  ['an older hub says so', (p: Phones) => (p.off = 404), 'This hub is too old to show a code here', /status of 404/],
  ['pairing that is paused says so in the hub’s words', (p: Phones) => (p.pair = {status: 409, json: {error: 'pairing is paused after 5 wrong codes'}}), 'No code: pairing is paused after 5 wrong codes.', /status of 409/],
] as const) {
  test(what, () =>
    hub.open('#tab=inbox&token=good', DESK, async page => {
      const made = await phones(page);
      set(made);
      await press(page);
      await dialog(page).getByText(said).waitFor();
      assert.equal(await code(page).count(), 0);
      if (made.off) assert.equal(codes(made), 0);
    }, expected));
}

test('the code is dark on white in the dark theme too', () =>
  hub.open('#tab=inbox&token=good', {...DESK, colorScheme: 'dark' as const}, async page => {
    await phones(page);
    await press(page);
    await code(page).waitFor();
    const [paper, ink] = await code(page).evaluate(svg => [...svg.children].map(part => getComputedStyle(part).fill.match(/[\d.]+/g)!.slice(0, 3).map(Number)));
    assert.deepEqual(paper, [255, 255, 255]);
    assert.ok(ink.every(part => part < 40), `${ink}`);
  }));

test('a paired phone has no such entry', () =>
  hub.open('#tab=inbox&token=phone', DESK, async page => {
    await page.getByRole('link', {name: 'Panes'}).waitFor();
    assert.equal(await page.getByText('Connect a phone').count(), 0);
  }));
