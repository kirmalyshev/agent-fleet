// The First steps on an empty Inbox (#1899), at a laptop's width and a phone's. Invented data.
import assert from 'node:assert/strict';
import {after, before, suite, test} from 'node:test';
import {chromium, type Browser, type Page} from 'playwright';
import {fakeHub} from './fakeHub.ts';

let browser: Browser;
before(async () => {
  browser = await chromium.launch();
});
after(() => browser.close());

/** `ticks`: machine, repository, coordinator, agent. `PICTURES`: a directory to keep pictures in. */
async function open(ticks: string, width: number, run: (page: Page) => Promise<void>) {
  const [machine, repository, coordinator, agent] = [...ticks].map(c => c === 'x');
  const hub = await fakeHub(10_000, {first_steps: {machine, repository, coordinator, agent}, hosts: machine ? {studio: {repos: repository ? ['acme/shop'] : []}} : {}});
  hub.change(items => void items.splice(0));
  if (!coordinator) hub.given(g => void (g.coordinator = null));
  const phone = width < 700;
  try {
    for (const colorScheme of process.env.PICTURES ? (['light', 'dark'] as const) : (['light'] as const)) {
      const context = await browser.newContext({viewport: {width, height: phone ? 844 : 900}, hasTouch: phone, isMobile: phone, colorScheme});
      const problems: string[] = [];
      context.on('weberror', error => problems.push(error.error().message));
      const page = await context.newPage();
      await page.goto(`${hub.url}#tab=inbox&token=good`);
      await page.getByRole('textbox').waitFor();
      await run(page);
      if (process.env.PICTURES) await page.screenshot({path: `${process.env.PICTURES}/${ticks.replaceAll('-', 'o')}-${width}-${colorScheme}.png`});
      assert.deepEqual(problems, []);
      await context.close();
    }
  } finally {
    hub.close();
  }
}

const list = (page: Page) => page.locator('[data-first-steps]');
const words = (page: Page) => page.locator('body').innerText();

suite('the first steps on an empty Inbox', () => {
  for (const width of [1440, 390]) {
    test(`with nothing done, one command at ${width} px`, () =>
      open('----', width, async page => {
        await list(page).waitFor();
        assert.equal(await page.locator('[data-command]').count(), 1);
        const said = await words(page);
        assert.match(said, /agent-fleet setup/);
        assert.match(said, /The first steps are below/);
        assert.doesNotMatch(said, /agent-fleet coordinator|Start new/);
      }));

    test(`with the agent missing, the field above at ${width} px`, () =>
      open('xxx-', width, async page => {
        await list(page).waitFor();
        assert.equal(await page.locator('[data-command]').count(), 1);
        const said = await words(page);
        assert.match(said, /Write what you want in the field above/);
        assert.match(said, /agent-fleet spawn acme\/shop#ISSUE/);
        assert.doesNotMatch(said, /Start new/);
      }));

    test(`gone with all four at ${width} px`, () =>
      open('xxxx', width, async page => {
        assert.equal(await list(page).count(), 0);
      }));
  }
});
