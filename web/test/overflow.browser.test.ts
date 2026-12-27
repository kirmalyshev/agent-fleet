// The harness's own `overflow`: a table's box that starts to scroll a moment late is waited for,
// and one that stays clipped fails in words (#2526).
import assert from 'node:assert/strict';
import {after, before, test} from 'node:test';
import type {Browser} from 'playwright';
import {engine} from './engine.ts';
import {overflow} from './harness.ts';

let browser: Browser;
before(async () => void (browser = await engine.launch()));
after(() => browser.close());

/** A phone's page with a table twice its width, in a box with this `overflow-x`. */
async function shown(box: string, settleMs?: number, later?: {ms: number; box: string}) {
  const page = await browser.newPage({viewport: {width: 390, height: 600}});
  try {
    await page.setContent(`<main><div id="box" style="overflow-x: ${box}"><table style="width: 800px"><tr><td>one</td><td>two</td></tr></table></div></main>`);
    if (later) await page.evaluate(({ms, box}) => void setTimeout(() => (document.getElementById('box')!.style.overflowX = box), ms), later);
    return await overflow(page, settleMs);
  } finally {
    await page.close();
  }
}

test('a table in a box that scrolls is not listed', async () => assert.deepEqual(await shown('auto'), []));

test('a box that starts to scroll a moment late is waited for', async () => assert.deepEqual(await shown('clip', undefined, {ms: 500, box: 'auto'}), []));

test('a table clipped for good fails, and says that it cannot be scrolled', async () => {
  const [said] = await shown('clip', 200);
  assert.equal(said, '1 table(s) cut off for good: the box clips it and cannot be scrolled');
});
