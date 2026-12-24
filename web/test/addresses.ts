// What the address tests share: the page as built, on a fake hub.
import assert from 'node:assert/strict';
import {after, before} from 'node:test';
import {chromium, type Browser, type BrowserContext, type Page} from 'playwright';
import {fakeHub} from './fakeHub.ts';
import {fleet} from './kanbanFleet.ts';

let browser: Browser;
before(async () => {
  browser = await chromium.launch();
});
after(() => browser.close());

type Run = (page: Page, root: string, hub: Awaited<ReturnType<typeof fakeHub>>, context: BrowserContext) => Promise<void>;

export async function open(run: Run, width = 1440) {
  const hub = await fakeHub(600_000, fleet());
  const context = await browser.newContext({viewport: {width, height: 900}});
  const problems: string[] = [];
  context.on('weberror', error => problems.push(error.error().message));
  try {
    await run(await context.newPage(), new URL(hub.url).origin, hub, context);
    assert.deepEqual(problems, []);
  } finally {
    await context.close();
    hub.close();
  }
}

export const at = (page: Page) => {
  const {search, hash} = new URL(page.url());
  return search + hash;
};
export const heading = (page: Page, name: string) => page.getByRole('heading', {level: 1, name}).waitFor();
export const signIn = async (page: Page, root: string) => {
  await page.goto(`${root}/#token=good`);
  await heading(page, 'Inbox');
};
