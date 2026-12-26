// Start new on an iPhone (#1643): WebKit with touch, the engine the other browser tests do not run.
// Skipped where WebKit cannot start, unless `AGENT_FLEET_REQUIRE_WEBKIT` is set (its CI job).
import assert from 'node:assert/strict';
import {after, before, test} from 'node:test';
import {devices, webkit, type Browser, type Page} from 'playwright';
import {soon} from './clock.ts';
import {fakeHub} from './fakeHub.ts';

let browser: Browser | undefined;
before(async () => {
  try {
    browser = await webkit.launch();
  } catch (error) {
    if (process.env.AGENT_FLEET_REQUIRE_WEBKIT) throw error;
  }
});
after(() => browser?.close());

type Hub = Awaited<ReturnType<typeof fakeHub>>;

const PHONE = devices['iPhone 14'];
/** What an iPhone's keyboard takes of the screen's height in portrait, its bar included. */
const KEYBOARD = 336;

/** A signed-in Inbox on an iPhone; fails on a script error or a policy violation. */
async function onPhone(skip: () => void, run: (page: Page, hub: Hub) => Promise<void>) {
  if (!browser) return skip();
  const hub = await fakeHub();
  const context = await browser.newContext(PHONE);
  const problems: string[] = [];
  context.on('weberror', error => problems.push(error.error().message));
  context.on('console', said => {
    if (/Content Security Policy/.test(said.text())) problems.push(said.text());
  });
  try {
    const page = await context.newPage();
    await page.clock.install();
    await page.goto(`${hub.url}#tab=inbox&token=good`);
    await page.locator('a[href="#inbox/first"]').waitFor();
    await run(page, hub);
    assert.deepEqual(problems, []);
  } finally {
    await context.close();
    hub.close();
  }
}

const field = (page: Page) => page.getByRole('textbox', {name: 'What should the fleet do?'});
const send = (page: Page) => page.locator('[data-give-task]').getByRole('button', {name: 'Send'});

/** Whether what lies at Send's middle is Send. */
const isOnTop = (page: Page) =>
  send(page).evaluate(button => {
    const {x, y, width, height} = button.getBoundingClientRect();
    return button.contains(document.elementFromPoint(x + width / 2, y + height / 2));
  });

/** Above the keyboard's top edge as the page stands, and a tap at its middle reaches it. */
async function inReach(page: Page) {
  // On a touch screen a Dialog that is still entering holds taps back, under a clear cover
  // (Astryx's `holdEntranceInput`), which goes just after its animations end. A cover that stays
  // fails below. Real time: the page's clock is the test's.
  await page.evaluate(() => Promise.allSettled(document.querySelector('dialog[open]')?.getAnimations().map(a => a.finished) ?? []).then(() => undefined));
  for (const until = Date.now() + 5000; Date.now() < until && !(await isOnTop(page)); ) await new Promise(done => setTimeout(done, 20));
  const box = (await send(page).boundingBox())!;
  const {width} = PHONE.viewport;
  // Playwright draws no keyboard. As on an iPhone, it lies over the page, which keeps its size.
  const height = PHONE.viewport.height - KEYBOARD;
  assert.ok(box.x >= 0 && box.y >= 0 && box.x + box.width <= width && box.y + box.height <= height, `Send at ${JSON.stringify(box)}, the keyboard from ${height}`);
  assert.ok(await isOnTop(page), 'something lies over Send');
}

/** Types, and taps Send once where the keyboard leaves it. */
async function sendOnce(page: Page, text: string) {
  const size = await field(page).evaluate(el => parseFloat(getComputedStyle(el).fontSize));
  assert.ok(size >= 16, `iOS zooms into a field of ${size} px`);
  await page.keyboard.type(text);
  await inReach(page);
  await send(page).tap();
}

async function stands(page: Page, hub: Hub, text: string) {
  await soon(page, page.locator('[data-given]').getByText(/^sent ·/).first().waitFor());
  await page.locator('[data-given]').getByText(text).waitFor();
  assert.deepEqual(hub.tasks.map(t => t.text), [text]);
}

test('a tap on Start new opens the window over open questions, and one tap on Send sends once', t =>
  onPhone(t.skip.bind(t), async (page, hub) => {
    await page.getByRole('button', {name: 'Start new'}).tap();
    const dialog = page.getByRole('dialog', {name: 'What should the fleet do?'});
    await dialog.waitFor();
    // The field has the focus, so iOS raises the keyboard without a second tap.
    await page.waitForFunction(() => document.activeElement?.tagName === 'TEXTAREA');
    await sendOnce(page, 'tidy the release notes');
    await dialog.waitFor({state: 'detached'});
    await stands(page, hub, 'tidy the release notes');
  }));

test('with no questions the page has the field: a tap takes it, and one tap on Send sends once', t =>
  onPhone(t.skip.bind(t), async (page, hub) => {
    hub.change(() => []);
    await soon(page, field(page).waitFor());
    assert.equal(await page.getByRole('button', {name: 'Start new'}).count(), 0);
    await field(page).tap();
    await sendOnce(page, 'tidy the release notes');
    await stands(page, hub, 'tidy the release notes');
  }));
