// Takes the README's picture of the Stats tab (#2573): the built page, dark, fed the invented data
// of `fieldFixture.ts`. `bun run picture:stats` writes docs/images/stats.png. Needs ffmpeg and
// Playwright's Chromium, as `docs/images/render-diagrams.py` does.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {mkdtempSync, rmSync, statSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {chromium} from 'playwright';
import {appFile, boardPage} from './appFiles.ts';
import {didOf, diskOf, fieldOf, namesOf, TODAY} from './fieldFixture.ts';
import {BOARD} from './fixture.ts';
import {fontAt} from './fontFiles.ts';

const OUT = fileURLToPath(new URL('../../docs/images/stats.png', import.meta.url));
const HUB = 'http://hub.invalid/';
const answers: Record<string, unknown> = {'/board': BOARD, '/did': didOf(), '/did/names': namesOf(), '/did/field': fieldOf(), '/disk': diskOf(), '/kept': []};

const work = mkdtempSync(join(tmpdir(), 'stats-picture-'));
const shot = join(work, 'stats.png');
const browser = await chromium.launch();
try {
  const page = await browser.newPage({viewport: {width: 1280, height: 1000}, deviceScaleFactor: 1, colorScheme: 'dark', timezoneId: 'UTC'});
  const errors: string[] = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.clock.setFixedTime(`${TODAY}T18:00:00Z`);
  await page.route('**/*', route => {
    const {pathname} = new URL(route.request().url());
    if (pathname === '/') return route.fulfill({contentType: 'text/html; charset=utf-8', body: boardPage()});
    const script = appFile(pathname);
    if (script !== undefined) return route.fulfill({contentType: 'text/javascript', body: script});
    const font = fontAt(pathname);
    if (font) return route.fulfill({contentType: 'font/woff2', body: font});
    return pathname in answers ? route.fulfill({json: answers[pathname]}) : route.fulfill({status: 404});
  });
  await page.goto(`${HUB}#tab=stats&token=picture`);
  await page.locator('[data-square]').first().waitFor();
  await page.evaluate(() => document.fonts.ready);
  await page.screenshot({path: shot, animations: 'disabled'});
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
