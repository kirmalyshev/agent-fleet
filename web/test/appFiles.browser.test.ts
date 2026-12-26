// The page's script is a file of its build (#2090): a page whose script is not there loads again
// once, and never in a loop.
import assert from 'node:assert/strict';
import {test} from 'node:test';
import {BOARD} from './fixture.ts';
import {fakeHub} from './harness.ts';

/** How many of the next requests for the script find none. */
let gone = 0;
const {open, asked} = fakeHub(path => {
  if (path === '/board') return BOARD;
  if (path === 'app:main.js' && gone > 0) return (gone--, false);
  // The browser's own clock: the test one has no record of how the page was loaded.
}, {clock: false});
/** One for each load of the page. */
const loads = () => asked.filter(path => path === '/board/app/test/main.js').length;
const SAID = 'The board did not load. Reload the page.';
const run = (missing: number, check: Parameters<typeof open>[2]) => {
  gone = missing;
  asked.length = 0;
  return open('#token=good', {}, check, /status of 404/);
};

test('a script that is gone once is got by loading again', () =>
  run(1, async page => {
    await page.getByText('Ship the cart?').first().waitFor();
    assert.equal(loads(), 2);
  }));

test('a script that stays gone loads the page again once, and then says so', () =>
  run(Infinity, async page => {
    await page.getByText(SAID).waitFor();
    await page.waitForTimeout(1000);
    assert.equal(loads(), 2);
  }));

// A page open since before the files gets a 404 for its own code and reloads (the Rust test
// `the_pages_files_are_served_under_the_builds_hash_and_no_other` holds the 404).
test('the page an old page reloads into does not reload again when its script is gone', () =>
  run(0, async page => {
    await page.getByText('Ship the cart?').first().waitFor();
    gone = Infinity;
    await page.reload();
    await page.getByText(SAID).waitFor();
    await page.waitForTimeout(1000);
    assert.equal(loads(), 2);
  }));
