// A yes to a merge pressed on the board is an approval, and nothing else on the card is (#2898).
// The hub says which card asks for a merge; the page never reads it out of an option's words.
import assert from 'node:assert/strict';
import {availableParallelism} from 'node:os';
import {after, before, suite, test} from 'node:test';
import {chromium, type Browser, type Locator, type Page} from 'playwright';
import {arrived, fakeHub} from './fakeHub.ts';

const HEAD = '0123456789abcdef0123456789abcdef01234567';
const MERGE = {repo: 'acme/shop', pr: 9, head: HEAD};
const YES = 'Approve this merge';

let browser: Browser;
before(async () => {
  browser = await chromium.launch();
});
after(() => browser.close());

type Hub = Awaited<ReturnType<typeof fakeHub>>;

/** The fake hub's third question as a merge card, marked as the hub marks one unless `isMarked` is off. */
async function open(run: (page: Page, hub: Hub, card: Locator) => Promise<void>, {isMarked = true, rule = 'merge approval', width = 1440} = {}) {
  const hub = await fakeHub();
  hub.change(items => {
    const [, , third] = items;
    third.ask = {...third.ask, question: isMarked ? `Merge acme/shop#9 at ${HEAD}?` : 'Merge the new checkout?', options: ['Yes, merge', 'No'], rule, why: 'A user sees it.'};
    if (isMarked) third.merge = MERGE;
  });
  const isPhone = width < 768;
  const context = await browser.newContext({viewport: {width, height: 900}, ...(isPhone && {hasTouch: true, isMobile: true})});
  try {
    const page = await context.newPage();
    await page.clock.install();
    await page.goto(`${hub.url}#tab=inbox&token=good`);
    if (isPhone) await page.locator('a[href="#inbox/third"]').click();
    const card = page.locator('[data-card="third"]');
    await card.getByRole('textbox').waitFor();
    await settle(page);
    await run(page, hub, card);
  } finally {
    await context.close();
    hub.close();
  }
}

/** Waits out the half second in which no answer is taken after the focus moved. */
const settle = (page: Page) => page.clock.runFor(600);
const button = (card: Locator, name: string) => card.getByRole('button', {name, exact: true});
const sent = (hub: Hub) => hub.posts.map(p => [p.answer, p.approve, p.replaces]);
/** What the hub holds for the card, sent at once. */
async function deliver(page: Page, hub: Hub, card: Locator) {
  hub.send('third');
  await page.clock.runFor(4000);
  await button(card, 'Change').waitFor();
}

suite('a card that asks for a merge', {concurrency: availableParallelism()}, () => {
  for (const width of [1440, 390]) {
    test(`its own button approves, and says what (${width})`, () =>
      open(async (_, hub, card) => {
        await card.getByText('acme/shop#9 at 0123456', {exact: true}).waitFor();
        assert.equal(await card.getByTitle(HEAD).count(), 1);
        // The question names the full head: on a phone it wraps, whole.
        const heading = await card.page().getByRole('heading', {name: new RegExp(HEAD)}).boundingBox();
        const end = await card.page().getByText(new RegExp(`at ${HEAD}`)).first().evaluate(e => { const r = document.createRange(); r.selectNodeContents(e); return r.getBoundingClientRect().right; });
        assert.ok(heading && end <= width, `the heading ends at ${end}`);
        // The asker's options are text: no button has their words.
        await card.getByText('Yes, merge').waitFor();
        assert.equal(await card.getByRole('button', {name: /Yes, merge|^No$/}).count(), 0);
        // On a phone the fixed foot has the answers alone: the list scrolls with the page.
        const inFoot = await button(card, YES).evaluate(press => {
          let foot = press.parentElement;
          while (foot && !/auto|scroll/.test(getComputedStyle(foot).overflowY)) foot = foot.parentElement;
          return !!foot?.textContent?.includes('The asker listed:');
        });
        if (width < 768) assert.equal(inFoot, false);
        await card.getByText('The asker listed:').waitFor();
        await button(card, YES).click();
        await arrived(hub.posts, 1);
        assert.deepEqual(sent(hub), [[YES, true, undefined]]);
        await (width < 768 ? card.page().getByText(/You approved the merge of acme\/shop#9 at 0123456\./) : card.getByText(/You approved the merge of acme\/shop#9 at 0123456\./)).waitFor();
      }, {width}));
  }

  test('"Not yet…" asks what should change and approves nothing', () =>
    open(async (page, hub, card) => {
      await button(card, 'Not yet…').click();
      await card.getByRole('textbox', {name: 'What should change?'}).fill('the phone page first');
      assert.equal(hub.posts.length, 0);
      assert.equal(await button(card, 'Back').count(), 1);
      await settle(page);
      await button(card, 'Send with this note').click();
      await arrived(hub.posts, 1);
      assert.deepEqual(sent(hub), [['Not yet — the phone page first', false, undefined]]);
      await card.getByText(/The merge is not approved\./).waitFor();
    }));

  test('words go with the approval, and by themselves send nothing', () =>
    open(async (page, hub, card) => {
      const field = card.getByRole('textbox');
      await field.fill('tell the shop team');
      await card.getByText('the merge does not wait for your words', {exact: false}).waitFor();
      await field.press('ControlOrMeta+Enter');
      assert.equal(await button(card, 'Send my words').count(), 0);
      await settle(page);
      assert.equal(hub.posts.length, 0);
      await button(card, YES).click();
      await arrived(hub.posts, 1);
      assert.deepEqual(sent(hub), [[`${YES} — tell the shop team`, true, undefined]]);
    }));

  test('no key chooses', () =>
    open(async (page, hub, card) => {
      await card.focus();
      await settle(page);
      for (const key of ['1', '2', '9', 'ControlOrMeta+Enter']) await page.keyboard.press(key);
      await settle(page);
      assert.equal(hub.posts.length, 0);
      assert.equal(await button(card, YES).count(), 1);
    }));

  test('Undo and Change keep what was approved apart from what was not', () =>
    open(async (page, hub, card) => {
      await button(card, YES).click();
      await button(card, 'Undo').click();
      await button(card, 'Not yet…').waitFor();
      assert.equal(hub.item('third').pending, null);
      await card.getByRole('textbox').fill('later');
      await settle(page);
      await button(card, 'Not yet…').click();
      await arrived(hub.posts, 2);
      assert.equal(hub.item('third').pending?.approve, false);
      await deliver(page, hub, card);

      await button(card, 'Change').click();
      await settle(page);
      await button(card, YES).click();
      await arrived(hub.posts, 3);
      assert.equal(hub.item('third').pending?.approve, true);
      await deliver(page, hub, card);
      await card.getByText(/You approved the merge/).waitFor();

      await button(card, 'Change').click();
      await card.getByRole('textbox').fill('wait');
      await settle(page);
      await button(card, 'Not yet…').click();
      await arrived(hub.posts, 4);
      const back = String(hub.posts[2].answer);
      assert.deepEqual(sent(hub), [[YES, true, undefined], ['Not yet — later', false, undefined], [back, true, 'Not yet — later'], ['Not yet — wait', false, back]]);
      assert.ok(back.startsWith(YES), back);
      await button(card, 'Undo').click();
      await card.getByText(/You approved the merge/).waitFor();
      assert.equal(hub.item('third').answer?.approve, true, 'an Undo of the no leaves the yes');
    }));

  test('a press that failed is sent again as what it was', () =>
    open(async (page, hub, card) => {
      hub.unreachable = true;
      await button(card, YES).click();
      await button(card, 'Try again').waitFor();
      hub.unreachable = false;
      await settle(page);
      await button(card, 'Try again').click();
      await arrived(hub.posts, 1);
      assert.deepEqual(sent(hub), [[YES, true, undefined]]);
    }));

  for (const approve of [true, false]) {
    test(`an answer given elsewhere first is shown as it is (${approve ? 'approved' : 'not approved'})`, () =>
      open(async (page, hub, card) => {
        // Not told to the page: its board is the old one until the press.
        hub.item('third').pending = {answer: 'ok', approve, held: 'other', until: new Date(Date.now() + 60_000).toISOString()};
        if (approve) await card.getByRole('textbox').fill('later');
        await settle(page);
        await button(card, approve ? 'Not yet…' : YES).click();
        await card.getByText(approve ? 'Approved first elsewhere:' : 'Answered first elsewhere:', {exact: false}).waitFor();
        assert.equal(hub.item('third').pending?.approve, approve);
      }));
  }

  test('a merge card the hub does not mark approves nothing and says why', () =>
    open(async (_, hub, card) => {
      await card.getByText('an answer here approves no merge', {exact: false}).waitFor();
      assert.equal(await button(card, YES).count(), 0);
      await card.getByRole('button', {name: /^Yes, merge/}).click();
      await arrived(hub.posts, 1);
      assert.deepEqual(sent(hub), [['Yes, merge', false, undefined]]);
    }, {isMarked: false}));

  test('a card of another rule is as before', () =>
    open(async (page, hub, card) => {
      assert.equal(await card.getByText('approves no merge', {exact: false}).count(), 0);
      await card.focus();
      await settle(page);
      await page.keyboard.press('1');
      await arrived(hub.posts, 1);
      assert.deepEqual(sent(hub), [['Yes, merge', false, undefined]]);
    }, {isMarked: false, rule: 'money'}));
});
