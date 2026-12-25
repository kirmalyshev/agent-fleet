// Takes the README's picture of the disk card (#1821): the built page on its Hosts tab, dark, fed
// the invented data of `diskFixture.ts`. `bun run picture:disk` writes docs/images/disk-card.png.
// Needs ffmpeg and Playwright's Chromium, as `docs/images/render-diagrams.py` does.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {mkdtempSync, readFileSync, rmSync, statSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {chromium} from 'playwright';
import {diskOf, TODAY} from './diskFixture.ts';
import {BOARD} from './fixture.ts';

const OUT = fileURLToPath(new URL('../../docs/images/disk-card.png', import.meta.url));
const HUB = 'http://hub.invalid/';
const answers: Record<string, unknown> = {'/board': BOARD, '/disk': diskOf(), '/kept': []};

const work = mkdtempSync(join(tmpdir(), 'disk-picture-'));
const shot = join(work, 'card.png');
const browser = await chromium.launch();
try {
  const page = await browser.newPage({viewport: {width: 1100, height: 1600}, deviceScaleFactor: 2, colorScheme: 'dark', timezoneId: 'UTC'});
  const errors: string[] = [];
  page.on('pageerror', error => errors.push(error.message));
  // The card writes today's date and draws a column up to it.
  await page.clock.setFixedTime(`${TODAY}T18:00:00Z`);
  await page.route('**/*', route => {
    const {pathname} = new URL(route.request().url());
    if (pathname === '/') return route.fulfill({contentType: 'text/html; charset=utf-8', body: readFileSync(new URL('../../src/board-next.html', import.meta.url))});
    if (pathname === '/board/late.js') return route.fulfill({contentType: 'text/javascript', body: readFileSync(new URL('../../src/board-late.js', import.meta.url))});
    return pathname in answers ? route.fulfill({json: answers[pathname]}) : route.fulfill({status: 404});
  });
  await page.goto(`${HUB}#tab=hosts&token=picture`);
  // The smallest element that holds both the card's heading and its footnote.
  const card = page.locator('div').filter({has: page.getByRole('heading', {name: 'Disk space cleared'})}).filter({hasText: "Counted from the fleet's own log"}).filter({has: page.locator('table')}).last();
  await card.getByRole('button', {name: /^recipes-app/}).waitFor();
  await page.evaluate(() => document.fonts.ready);
  await card.screenshot({path: shot, animations: 'disabled'});
  assert.deepEqual(errors, []);
  // A palette of 256 colours: the same pixels across, a third of the bytes.
  const palette = 'split[a][b];[a]palettegen=stats_mode=single[p];[b][p]paletteuse=dither=none';
  execFileSync('ffmpeg', ['-loglevel', 'error', '-y', '-i', shot, '-vf', palette, OUT], {stdio: 'inherit'});
} finally {
  await browser.close();
  rmSync(work, {recursive: true, force: true});
}
const bytes = statSync(OUT).size;
assert.ok(bytes <= 250_000, `${OUT} is ${bytes} bytes, over 250 kB`);
console.log(`${OUT}: ${Math.ceil(bytes / 1000)} kB`);
