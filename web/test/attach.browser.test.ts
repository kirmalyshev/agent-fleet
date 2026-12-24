// Files in the fields that write to an agent (#1713), in a real browser, against a fake hub whose
// uploads are played here. Invented content.
import assert from 'node:assert/strict';
import {after, before, test} from 'node:test';
import {chromium, type Browser, type Page, type Route} from 'playwright';
import {arrived, fakeHub} from './fakeHub.ts';

let browser: Browser;
before(async () => {
  browser = await chromium.launch();
});
after(() => browser.close());

const ID = '01ARZ3NDEKTSV4RRFFQ69G5FAV';
const reference = (name: string) => `[file "${name}" af:${ID}.txt]`;
const PHONE = {width: 390, height: 844};
const DESK = {width: 1440, height: 900};

type Uploads = {held: (() => void)[]; refuse: string | null; holds: boolean};
type Hub = Awaited<ReturnType<typeof fakeHub>>;

async function open(run: (page: Page, hub: Hub, uploads: Uploads) => Promise<void>, viewport = DESK, hash = '#tab=inbox&token=good') {
  const hub = await fakeHub();
  const context = await browser.newContext({viewport, hasTouch: viewport === PHONE, isMobile: viewport === PHONE});
  const uploads: Uploads = {held: [], refuse: null, holds: false};
  const problems: string[] = [];
  context.on('weberror', error => problems.push(error.error().message));
  context.on('console', said => void (/Content Security Policy/.test(said.text()) && problems.push(said.text())));
  try {
    const page = await context.newPage();
    await page.route(/\/files\?name=/, async (route: Route) => {
      const name = new URL(route.request().url()).searchParams.get('name')!;
      if (uploads.holds) await new Promise<void>(done => uploads.held.push(done));
      if (uploads.refuse) return route.fulfill({status: 400, json: {error: uploads.refuse}});
      return route.fulfill({json: {file: `${ID}.txt`, name, marker: reference(name)}});
    });
    await page.goto(hub.url + hash);
    await run(page, hub, uploads);
    assert.deepEqual(problems, []);
  } finally {
    await context.close();
    hub.close();
  }
}

const card = (page: Page) => page.locator('[data-card="first"]');
const notes = {name: 'notes.txt', mimeType: 'text/plain', buffer: Buffer.from('words')};
const pick = (page: Page, within = '[data-card="first"]') => page.locator(`${within} input[type=file]`).first().setInputFiles(notes);
const field = (page: Page) => card(page).getByRole('textbox');
const send = (page: Page) => card(page).getByRole('button', {name: /^Send/});

/** A file pasted or dropped into `area`, as the browser hands one over. */
const hand = (page: Page, how: 'paste' | 'drop', name: string, type: string) =>
  field(page).evaluate(
    (area, [how, name, type]) => {
      const data = new DataTransfer();
      const png = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhWpH9QAAAABJRU5ErkJggg==';
      data.items.add(new File([Uint8Array.from(atob(png), c => c.charCodeAt(0))], name, {type}));
      area.dispatchEvent(
        how === 'paste' ? new ClipboardEvent('paste', {clipboardData: data, bubbles: true, cancelable: true}) : new DragEvent('drop', {dataTransfer: data, bubbles: true, cancelable: true}),
      );
    },
    [how, name, type] as const,
  );

test('a picked file stands in the text by name and goes out as its reference', () =>
  open(async (page, hub) => {
    await field(page).fill('see ');
    await pick(page);
    await card(page).locator('[data-attached="done"]').waitFor();
    assert.equal(await field(page).inputValue(), 'see [notes.txt] ');
    await send(page).click();
    await arrived(hub.posts, 1);
    assert.equal(hub.posts[0].answer, `see ${reference('notes.txt')}`);
    await card(page).getByText('[notes.txt]').first().waitFor();
    assert.doesNotMatch((await card(page).textContent())!, /af:/);
  }));

test('a pasted picture and a dropped file each get a chip, and several go at once', () =>
  open(async page => {
    await hand(page, 'paste', 'image.png', 'image/png');
    await hand(page, 'drop', 'log.txt', 'text/plain');
    await card(page).locator('[data-attached="done"]').nth(1).waitFor();
    assert.equal(await field(page).inputValue(), '[image.png] [log.txt] ');
    await card(page).getByRole('list', {name: 'Attached files'}).locator('img').waitFor();
  }));

test('a send waits for the upload, and says so', () =>
  open(async (page, hub, uploads) => {
    uploads.holds = true;
    await pick(page);
    await card(page).getByText('Waiting for a file to upload.').waitFor();
    assert.ok(await send(page).isDisabled());
    // The key sends nothing either.
    await field(page).press('Control+Enter');
    uploads.held.forEach(done => done());
    await card(page).locator('[data-attached="done"]').waitFor();
    assert.ok(await send(page).isEnabled());
    assert.equal(hub.posts.length, 0);
  }));

test('a refused file says why and keeps the text; removing it lets the text go', () =>
  open(async (page, hub, uploads) => {
    uploads.refuse = 'only pictures (PNG, JPEG, GIF, WebP) and text files';
    await field(page).fill('keep me');
    await pick(page);
    await card(page).getByText(/notes.txt was not uploaded: only pictures/).waitFor();
    assert.ok(await send(page).isDisabled());
    await card(page).getByRole('button', {name: 'Try notes.txt again'}).waitFor();
    await card(page).getByRole('button', {name: /Remove/}).click();
    assert.equal((await field(page).inputValue()).trim(), 'keep me');
    await send(page).click();
    await arrived(hub.posts, 1);
    assert.equal(hub.posts[0].answer, 'keep me');
  }));

test('on a phone the answer takes a file', () =>
  open(async (page, hub) => {
    await page.goto(`${hub.url}#inbox/first`);
    await page.getByRole('button', {name: 'Attach files'}).first().waitFor();
    await pick(page, 'body');
    await page.locator('[data-attached="done"]').waitFor();
  }, PHONE));

test('a task with a file goes out with its reference', () =>
  open(async (page, hub) => {
    await page.getByRole('button', {name: 'Start new'}).click();
    const dialog = page.getByRole('dialog');
    await dialog.getByRole('textbox').fill('read this');
    await dialog.locator('input[type=file]').setInputFiles(notes);
    await dialog.locator('[data-attached="done"]').waitFor();
    await dialog.getByRole('button', {name: 'Send'}).click();
    await arrived(hub.tasks, 1);
    assert.equal(hub.tasks[0].text, `read this ${reference('notes.txt')}`);
  }));

test('a draft with its file is kept over a reload, and an upload cut off by one says so', () =>
  open(async (page, _hub, uploads) => {
    await pick(page);
    await card(page).locator('[data-attached="done"]').waitFor();
    uploads.holds = true;
    await pick(page);
    await card(page).locator('[data-attached="uploading"]').waitFor();
    await page.reload();
    await card(page).locator('[data-attached="done"]').waitFor();
    await card(page).getByText(/notes.txt 2 was not uploaded: the page closed/).waitFor();
    assert.equal(await field(page).inputValue(), '[notes.txt] [notes.txt 2] ');
  }));

test('a file let go beside a field does not open in place of the board', () =>
  open(async page => {
    await card(page).waitFor();
    const prevented = await page.evaluate(() =>
      ['dragover', 'drop'].map(kind => {
        const data = new DataTransfer();
        data.items.add(new File(['bytes'], 'a.txt', {type: 'text/plain'}));
        return !document.body.dispatchEvent(new DragEvent(kind, {dataTransfer: data, bubbles: true, cancelable: true}));
      }),
    );
    assert.deepEqual(prevented, [true, true]);
  }));
