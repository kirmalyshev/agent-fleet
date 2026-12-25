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
const PNG = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhWpH9QAAAABJRU5ErkJggg==';

type Uploads = {held: (() => void)[]; refuse: string | null; holds: boolean};
type Hub = Awaited<ReturnType<typeof fakeHub>>;

async function open(run: (page: Page, hub: Hub, uploads: Uploads) => Promise<void>, viewport = DESK) {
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
    await page.goto(`${hub.url}#tab=inbox&token=good`);
    await page.locator('[data-card], a[href^="#inbox/"]').first().waitFor();
    await run(page, hub, uploads);
    assert.deepEqual(problems, []);
  } finally {
    await context.close();
    hub.close();
  }
}

const card = (page: Page, id = 'first') => page.locator(`[data-card="${id}"]`);
const notes = {name: 'notes.txt', mimeType: 'text/plain', buffer: Buffer.from('words')};
const field = (page: Page) => card(page).getByRole('textbox');
const send = (page: Page) => card(page).getByRole('button', {name: 'Send', exact: true});
const done = (page: Page, n = 0) => page.locator('[data-attached="done"]').nth(n).waitFor();

/** `+`, its menu, and the system's file window. */
async function pick(page: Page, at = card(page)) {
  const chooser = page.waitForEvent('filechooser');
  await at.getByRole('button', {name: 'Add files'}).click();
  await page.getByRole('menuitem', {name: 'Add photos & files'}).click();
  await (await chooser).setFiles(notes);
}

/** An event with a file, at `selector`. */
const hand = (page: Page, how: 'paste' | 'dragover' | 'drop', selector: string, name: string, type: string) =>
  page.locator(selector).first().evaluate(
    (node, [how, name, type, png]) => {
      const data = new DataTransfer();
      data.items.add(new File([Uint8Array.from(atob(png), c => c.charCodeAt(0))], name, {type}));
      const init = {bubbles: true, cancelable: true};
      return !node.dispatchEvent(how === 'paste' ? new ClipboardEvent('paste', {...init, clipboardData: data}) : new DragEvent(how, {...init, dataTransfer: data}));
    },
    [how, name, type, PNG] as const,
  );

test('a picked file is a tile, nothing is written into the text, and the reference goes after it', () =>
  open(async (page, hub) => {
    await field(page).fill('see');
    await pick(page);
    await done(page);
    assert.equal(await field(page).inputValue(), 'see');
    await card(page).getByText('Text', {exact: true}).waitFor();
    await send(page).click();
    await arrived(hub.posts, 1);
    assert.equal(hub.posts[0].answer, `see\n${reference('notes.txt')}`);
    // Sent, the file stands above the text as a tile.
    await card(page).getByRole('list', {name: 'Attached files'}).waitFor();
    assert.doesNotMatch((await card(page).textContent())!, /af:/);
  }));

test('a message may be files alone', () =>
  open(async (page, hub) => {
    assert.ok(await send(page).isDisabled());
    await pick(page);
    await done(page);
    await send(page).click();
    await arrived(hub.posts, 1);
    assert.equal(hub.posts[0].answer, reference('notes.txt'));
  }));

test('a pasted picture is a thumbnail that opens large', () =>
  open(async page => {
    await hand(page, 'paste', '[data-card="first"] textarea', 'image.png', 'image/png');
    await done(page);
    await card(page).getByRole('button', {name: /image.png/}).first().click();
    await page.getByRole('dialog').locator('img').waitFor();
  }));

test('a file dragged over the page shows the overlay, and goes to the card under the pointer', () =>
  open(async page => {
    assert.ok(await hand(page, 'dragover', 'body', 'a.txt', 'text/plain'), 'the browser does not open it');
    await page.getByText('Drop any file here to add it to the conversation').waitFor();
    assert.ok(await hand(page, 'drop', '[data-card="second"] h2', 'a.txt', 'text/plain'));
    await card(page, 'second').locator('[data-attached]').waitFor();
    assert.equal(await page.locator('[data-drop-overlay]').count(), 0);
    assert.equal(await page.locator('[data-attached]').count(), 1);
  }));

test('a file dropped on no field opens Start new with it', () =>
  open(async page => {
    await hand(page, 'drop', 'h1', 'a.txt', 'text/plain');
    await page.getByRole('dialog').locator('[data-attached]').waitFor();
  }));

test('send is off while a file goes up, with nothing said about it', () =>
  open(async (page, hub, uploads) => {
    uploads.holds = true;
    await field(page).fill('words');
    await pick(page);
    await card(page).getByLabel('Uploading notes.txt').waitFor();
    assert.ok(await send(page).isDisabled());
    await field(page).press('Control+Enter');
    assert.doesNotMatch((await card(page).textContent())!, /upload|%/i);
    uploads.held.forEach(release => release());
    await done(page);
    assert.ok(await send(page).isEnabled());
    assert.equal(hub.posts.length, 0);
  }));

test('a refused file says why in a toast, its tile goes and the text stays', () =>
  open(async (page, _hub, uploads) => {
    uploads.refuse = 'only pictures and text files';
    await field(page).fill('keep me');
    await pick(page);
    await page.getByText('notes.txt was not uploaded: only pictures and text files.').first().waitFor();
    assert.equal(await page.locator('[data-attached]').count(), 0);
    assert.equal(await field(page).inputValue(), 'keep me');
  }));

test('on a phone the answer takes a file', () =>
  open(async (page, hub) => {
    await page.goto(`${hub.url}#inbox/first`);
    const chooser = page.waitForEvent('filechooser');
    await page.getByRole('button', {name: 'Add files'}).click();
    await page.getByText('Add photos & files').click();
    await (await chooser).setFiles(notes);
    await done(page);
  }, PHONE));

test('a task with a file goes out with its reference', () =>
  open(async (page, hub) => {
    await page.getByRole('button', {name: 'Start new'}).click();
    const dialog = page.getByRole('dialog');
    await dialog.getByRole('textbox').fill('read this');
    await pick(page, dialog);
    await done(page);
    await dialog.getByRole('button', {name: 'Send', exact: true}).click();
    await arrived(hub.tasks, 1);
    assert.equal(hub.tasks[0].text, `read this\n${reference('notes.txt')}`);
  }));

test('a draft and its file are kept over a reload, and an upload cut off by one says so', () =>
  open(async (page, _hub, uploads) => {
    await field(page).fill('draft');
    await pick(page);
    await done(page);
    uploads.holds = true;
    await pick(page);
    await card(page).locator('[data-attached="uploading"]').waitFor();
    await page.reload();
    await page.getByText(/notes.txt was not uploaded: the page closed/).first().waitFor();
    await done(page);
    assert.equal(await page.locator('[data-attached]').count(), 1);
    assert.equal(await field(page).inputValue(), 'draft');
  }));

// #2090: to a finger the x has 44 px, and they are not the picture's middle.
test('on a phone, a tap in the middle of a picture opens it and a tap on its x removes it', () =>
  open(async page => {
    const png = (name: string) => ({name, mimeType: 'image/png', buffer: Buffer.from(PNG, 'base64')});
    await page.getByRole('button', {name: 'Start new'}).click();
    const chooser = page.waitForEvent('filechooser');
    await page.getByRole('dialog').getByRole('button', {name: 'Add files'}).click();
    await page.getByRole('menuitem', {name: 'Add photos & files'}).click();
    await (await chooser).setFiles([png('one.png'), png('two.png')]);
    await done(page, 1);
    const tiles = page.locator('[data-attached]');
    for (const i of [0, 1]) {
      const tile = (await tiles.nth(i).boundingBox())!;
      await page.touchscreen.tap(tile.x + tile.width / 2, tile.y + tile.height / 2);
      // The window, and the picture large over it.
      await page.locator('dialog[open]').nth(1).waitFor();
      await page.keyboard.press('Escape');
      await page.locator('dialog[open]').nth(1).waitFor({state: 'detached'});
      assert.equal(await tiles.count(), 2);
    }
    const boxes = await Promise.all([0, 1].map(async i => (await page.getByRole('button', {name: /^Remove/}).nth(i).boundingBox())!));
    assert.ok(boxes.every(box => box.width >= 44 && box.height >= 44), JSON.stringify(boxes));
    // Neither x takes any of the other picture.
    assert.ok(boxes[0].x + boxes[0].width <= (await tiles.nth(1).boundingBox())!.x, JSON.stringify(boxes));
    await page.getByRole('button', {name: 'Remove one.png'}).tap();
    await page.getByRole('button', {name: 'Remove one.png'}).waitFor({state: 'detached'});
    assert.equal(await tiles.count(), 1);
    await page.getByRole('button', {name: 'Remove two.png'}).waitFor();
  }, PHONE));

