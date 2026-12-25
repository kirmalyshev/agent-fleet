import assert from 'node:assert/strict';
import {beforeEach, test} from 'node:test';
import type {Page} from 'playwright';
import type {Flow} from '../src/rest.ts';
import {didOfDays} from './didFixture.ts';
import {rest} from './fleetFixture.ts';
import {fakeHub, overflow, shortened, widen} from './harness.ts';

/** Invented. */
const SHOP = 'acme/storefront-checkout-and-payments-service';
const flowNow = (): Flow => ({
  [SHOP]: {
    lead_min: {n: 0}, fix_rounds: 0, idle_seat_s: 0,
    waiting: [
      {pr: 41, state: 'InReview', age_s: 4000, title: 'Keep the basket when the payment provider redirects back without a session', author: 'agent:studio/shop/basket', reviewer: 'agent:studio/shop/review-of-the-basket-change'},
      {pr: 43, state: 'Ready', age_s: 300, author: 'agent:studio/shop/export-helper-with-a-very-long-name', why: 'every reviewer seat of the plan is taken until the quota window resets'},
    ],
    to_merge: [{pr: 39, state: 'Approved', age_s: 90, title: 'Show the delivery price first', author: 'agent:studio/shop/price', reviewer: 'GitHub'}],
  },
  'acme/docs': {lead_min: {n: 0}, fix_rounds: 0, idle_seat_s: 0, waiting: [], to_merge: []},
});
let flow = flowNow();
const data = rest();
const {open} = fakeHub(path => ({'/board': data, '/flow': flow, '/did': didOfDays()})[path]);
beforeEach(() => {
  flow = flowNow();
});

const PHONE = {viewport: {width: 390, height: 844}, hasTouch: true};
const DESK = {viewport: {width: 1440, height: 900}};
const hash = (tab: Page) => decodeURIComponent(new URL(tab.url()).hash);
const rows = (tab: Page) => tab.getByRole('main').getByRole('listitem').filter({has: tab.getByRole('link', {name: /#\d/})});
/** The link that holds the number beside `label`, in the first project. */
const number = (tab: Page, kind: 'review' | 'merge', project = SHOP) => tab.locator(`a[href="#flow/${kind}/${project}"]`);
const fits = async (tab: Page) => {
  assert.deepEqual(await overflow(tab), []);
  assert.deepEqual(await tab.evaluate(shortened), []);
  assert.equal(await tab.evaluate(() => [document.documentElement, ...document.querySelectorAll('main')].every(e => e.scrollWidth <= e.clientWidth)), true);
};

for (const options of [PHONE, DESK]) {
  const {width} = options.viewport;
  test(`at ${width} px each number opens the list of the PRs it counts, and Back returns`, () =>
    open('#tab=flow&token=good', options, async tab => {
      for (const [kind, title, count] of [['review', 'PRs waiting for review', 2], ['merge', 'PRs waiting for merge', 1]] as const) {
        const link = number(tab, kind);
        assert.equal(await link.textContent(), `${count}`);
        assert.equal(await link.evaluate(a => getComputedStyle(a).textDecorationLine), 'underline');
        if (width === 390) {
          const box = (await link.boundingBox())!;
          assert.ok(box.height >= 44 && box.width >= 44, `${box.width} x ${box.height}`);
          // The number stands under its label, not in the middle of its target.
          const offset = await link.evaluate(a => {
            const range = document.createRange();
            range.selectNodeContents(a);
            return range.getBoundingClientRect().left - a.closest('dd')!.parentElement!.querySelector('dt')!.getBoundingClientRect().left;
          });
          assert.ok(Math.abs(offset) <= 1, `${offset} px from its label`);
        }
        await link.focus();
        await tab.keyboard.press('Enter');
        await tab.getByRole('heading', {level: 1, name: title}).waitFor();
        assert.equal(hash(tab), `#flow/${kind}/${SHOP}`);
        assert.equal(await rows(tab).count(), count);
        await widen(tab);
        await fits(tab);
        if (width === 390) {
          for (const target of await tab.getByRole('main').getByRole('link').all()) assert.ok((await target.boundingBox())!.height >= 44);
        }
        await tab.goBack();
        await number(tab, kind).waitFor();
        assert.equal(await number(tab, kind).evaluate(a => a === document.activeElement), true);
      }
    }));
}

test('a row opens the PR on GitHub in a new tab, and says who and how long', () =>
  open('#tab=flow&token=good', DESK, async tab => {
    await number(tab, 'review').waitFor();
    await tab.goto(new URL(`#flow/review/${SHOP}`, tab.url()).href);
    const link = tab.getByRole('link', {name: new RegExp(`${SHOP}#41`)});
    assert.equal(await link.getAttribute('href'), `https://github.com/${SHOP}/pull/41`);
    assert.equal(await link.getAttribute('target'), '_blank');
    await tab.getByText('Keep the basket when the payment provider').waitFor();
    await tab.getByText('waiting 1h 06m · reviewer review-of-the-basket-change').waitFor();
    await tab.getByText('by export-helper-with-a-very-long-name').waitFor();
    await tab.getByText('no reviewer: every reviewer seat').waitFor();
  }));

test('none, and a project the log no longer has, say so in words', () =>
  open('#tab=flow&token=good', DESK, async tab => {
    await number(tab, 'review', 'acme/docs').click();
    await tab.getByText('No PR waits for a review.').waitFor();
    await tab.goto(new URL('#flow/merge/acme/docs', tab.url()).href);
    await tab.getByText('No PR waits for its merge.').waitFor();
    await tab.goto(new URL('#flow/review/acme/gone', tab.url()).href);
    await tab.getByText('The log has no flow for acme/gone.').waitFor();
    assert.equal(await rows(tab).count(), 0);
  }));

test('a hub from before sends no new field: the number and its list still work', () => {
  flow = {[SHOP]: {lead_min: {n: 0}, fix_rounds: 0, idle_seat_s: 0, waiting: [{pr: 7, state: 'Ready', age_s: 60}]}};
  return open('#tab=flow&token=good', DESK, async tab => {
    await number(tab, 'review').click();
    await tab.getByText('waiting 1m').waitFor();
    assert.equal(await rows(tab).count(), 1);
    await tab.goBack();
    await number(tab, 'review').waitFor();
    assert.equal(await tab.getByText('PRs waiting for merge').count(), 0);
    await tab.goto(new URL(`#flow/merge/${SHOP}`, tab.url()).href);
    await tab.getByText('This hub does not list these PRs yet.').waitFor();
  });
});

test('the title does not move when the answer arrives', () =>
  open('#tab=flow&token=good', PHONE, async tab => {
    await number(tab, 'review').waitFor();
    let answer = () => {};
    const held = new Promise<void>(done => (answer = done));
    await tab.route('**/flow', async route => {
      await held;
      await route.continue();
    });
    await tab.goto(new URL(`#flow/review/${SHOP}`, tab.url()).href);
    await tab.reload();
    await tab.getByText('Reading the log…').waitFor();
    const title = tab.getByRole('heading', {level: 1});
    const before = await title.boundingBox();
    answer();
    await rows(tab).first().waitFor();
    assert.deepEqual(await title.boundingBox(), before);
  }));

for (const options of [PHONE, DESK]) {
  test(`at ${options.viewport.width} px the table's number opens the PR on GitHub`, () =>
    open('#tab=flow&token=good', options, async tab => {
      const link = tab.getByRole('table').getByRole('link', {name: /#41/});
      assert.equal(await link.getAttribute('href'), `https://github.com/${SHOP}/pull/41`);
      assert.equal(await link.getAttribute('target'), '_blank');
      if (options === PHONE) assert.ok((await link.boundingBox())!.height >= 44);
      await widen(tab);
      await fits(tab);
    }));
}
