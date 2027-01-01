// Takes the pictures of #3251 from the built page with invented data: `bun test/sayPicture.ts <folder> [before]`.
import {chromium} from 'playwright';
import {appFile, boardPage} from './appFiles.ts';
import {fontAt} from './fontFiles.ts';
import {BARE, LINKED, board, linkedTalk, reportTalk, taskTalk} from './sayFixture.ts';

const [, , out = '.', mode = 'after'] = process.argv;
const isBefore = mode === 'before';
const browser = await chromium.launch();
for (const scheme of ['dark', 'light'] as const) {
  for (const [size, viewport] of [['wide', {width: 1280, height: 860}], ['phone', {width: 390, height: 1180}]] as const) {
    const context = await browser.newContext({viewport, colorScheme: scheme, deviceScaleFactor: 2, ...(size === 'phone' && {hasTouch: true, isMobile: true})});
    const shoot = async (name: string, hash: string, act?: (page: import('playwright').Page) => Promise<void>) => {
      const page = await context.newPage();
      page.on('pageerror', e => console.error(name, e.message));
      await page.route('**/*', route => {
        const {pathname, searchParams} = new URL(route.request().url());
        if (pathname === '/') return route.fulfill({contentType: 'text/html; charset=utf-8', body: boardPage()});
        const script = appFile(pathname);
        if (script !== undefined) return route.fulfill({contentType: 'text/javascript', body: script});
        const font = fontAt(pathname);
        if (font) return route.fulfill({contentType: 'font/woff2', body: font});
        if (pathname === '/board') return route.fulfill({json: board()});
        if (pathname === '/board/panes') return route.fulfill({json: {panes: []}});
        if (pathname === '/board/say') return route.fulfill({json: searchParams.get('task') === LINKED ? linkedTalk() : searchParams.get('task') ? taskTalk() : reportTalk()});
        return route.fulfill({status: 404});
      });
      await page.goto('http://hub.invalid/#tab=inbox&token=picture');
      await page.getByText('Sent to the coordinator').first().waitFor();
      await page.goto(`http://hub.invalid/${hash}`);
      await page.waitForTimeout(500);
      await act?.(page);
      await page.evaluate(() => document.fonts.ready);
      await page.waitForTimeout(400);
      await page.screenshot({path: `${out}/${mode}-${name}-${size}-${scheme}.png`, animations: 'disabled'});
      await page.close();
    };
    await shoot('task', `#tasks/task=${encodeURIComponent(BARE)}`);
    await shoot('linked', `#tasks/task=${encodeURIComponent(LINKED)}`);
    await shoot('kanban', '#kanban');
    await shoot('report', '#inbox', async page => {
      const more = page.getByRole('button', {name: 'Whole report'});
      if (await more.count()) await more.click();
      if (isBefore) return;
      await page.getByRole('button', {name: 'Reply'}).click();
      await page.getByRole('textbox', {name: 'Reply to this report'}).fill('The search is out now. Please start the import.');
    });
  }
}
await browser.close();
