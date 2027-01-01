import assert from 'node:assert/strict';
import {beforeEach, test} from 'node:test';
import type {Page} from 'playwright';
import type {Flow} from '../src/rest.ts';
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
let board: object = data;
const {open} = fakeHub(path => ({'/board': board, '/flow': flow})[path]);
beforeEach(() => {
  flow = flowNow();
  board = data;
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
          // And as near under its label as a plain value is.
          const [mine, plain] = await link.evaluate(a => {
            const gap = (dd: Element) => {
              // The words themselves: the link's box is taller than they are.
              const range = document.createRange();
              range.selectNodeContents(document.createTreeWalker(dd, NodeFilter.SHOW_TEXT).nextNode()!);
              return range.getBoundingClientRect().top - dd.parentElement!.querySelector('dt')!.getBoundingClientRect().bottom;
            };
            const own = a.closest('dd')!;
            return [gap(own), gap(own.closest('dl')!.querySelector('dd')!)];
          });
          assert.ok(Math.abs(mine - plain) <= 2, `${mine} px under its label, a plain value ${plain}`);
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

test('at 390 px the table fits, wraps its reason and says each state in words', () =>
  open('#tab=flow&token=good', PHONE, async tab => {
    await tab.getByText('In review').waitFor();
    await widen(tab);
    const wider = await tab.getByRole('table').first().evaluate(table => {
      const over: string[] = [];
      for (let el: Element | null = table; el; el = el.parentElement) if (el.scrollWidth > el.clientWidth + 1) over.push(`${el.tagName} ${el.scrollWidth} > ${el.clientWidth}`);
      return over;
    });
    assert.deepEqual(wider, []);
  }));

for (const options of [PHONE, DESK]) {
  test(`at ${options.viewport.width} px a list opens at the very top of the page`, () => {
    flow[SHOP].waiting = Array.from({length: 30}, (_, i) => ({pr: 100 + i, state: 'Ready', age_s: 300}));
    return open('#tab=flow&token=good', options, async tab => {
      // The table above the link draws in steps: all its rows first.
      await tab.locator('tbody tr').nth(29).waitFor();
      const link = number(tab, 'review', 'acme/docs');
      await link.scrollIntoViewIfNeeded();
      const scrolled = () => tab.evaluate(() => [document.scrollingElement!, ...document.querySelectorAll('*')].reduce((sum, el) => sum + el.scrollTop, 0));
      assert.ok((await scrolled()) > 0);
      await tab.evaluate(project => (location.hash = `#flow/review/${project}`), SHOP);
      await tab.getByRole('heading', {level: 1, name: 'PRs waiting for review'}).waitFor();
      assert.equal(await scrolled(), 0);
    });
  });
}

for (const [what, given] of [['the light or dark button', undefined], ['the start button too', {coordinator: null, sent: []}]] as const) {
  test(`at 390 px a long title wraps before the corner: ${what}`, () => {
    board = {...data, given};
    return open('#tab=flow&token=good', PHONE, async tab => {
      await number(tab, 'review').click();
      const title = tab.getByRole('heading', {level: 1, name: 'PRs waiting for review'});
      await title.waitFor();
      await tab.evaluate(() => document.fonts.ready);
      const buttons = [tab.getByRole('button', {name: /^Switch to /}), ...(given ? [tab.getByRole('button', {name: 'Start new'})] : [])];
      const mine = (await title.boundingBox())!;
      for (const button of buttons) {
        const box = (await button.boundingBox())!;
        assert.ok(mine.x + mine.width <= box.x || mine.y >= box.y + box.height, `title ${JSON.stringify(mine)} meets ${JSON.stringify(box)}`);
      }
      // And no word of it sticks out of its own box.
      assert.equal(await title.evaluate(h => h.scrollWidth <= h.clientWidth + 1), true);
    });
  });
}
