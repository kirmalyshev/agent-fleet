import assert from 'node:assert/strict';
import {test} from 'node:test';
import {didOf, diskOf, fieldOf, namesOf, TODAY} from './fieldFixture.ts';
import {BOARD} from './fixture.ts';
import {fakeHub, overflow} from './harness.ts';

const hub = fakeHub(path => ({'/board': BOARD, '/did': didOf(), '/did/names': namesOf(), '/did/field': fieldOf(), '/disk': diskOf()})[path], {now: Date.parse(`${TODAY}T18:00:00Z`)});
// A disk measured from the fifth day on.
const measuredFrom = (day: string) => {
  const told = diskOf();
  return {...told, measured: {...told.measured!, since: `${day}T09:00:00Z`, cuts: told.measured!.cuts!.filter(c => c.day >= day)}};
};
const late = fakeHub(path => ({'/board': BOARD, '/did': didOf(), '/did/names': namesOf(), '/did/field': fieldOf(), '/disk': measuredFrom('2026-03-20')})[path], {now: Date.parse(`${TODAY}T18:00:00Z`)});
// A hub from before the route.
const older = fakeHub(path => ({'/board': BOARD, '/did': {}, '/disk': diskOf()})[path]);
const bare = fakeHub(path => ({'/board': BOARD, '/did': didOf(), '/did/names': namesOf(), '/did/field': {...fieldOf(), changes: []}, '/disk': diskOf()})[path], {now: Date.parse(`${TODAY}T18:00:00Z`)});

for (const width of [390, 1440]) {
  test(`Stats: every view and tile fits, at ${width} px`, () =>
    hub.open('#tab=stats&token=good', {viewport: {width, height: 900}}, async tab => {
      for (const view of [/^Work/, width < 640 ? 'Asked' : 'Questions', 'Tokens', 'Disk']) {
        await tab.getByRole('radio', {name: view}).click();
        await tab.locator('[data-square]').first().waitFor();
        assert.deepEqual(await overflow(tab), []);
      }
      for (const title of ['Sent back', 'Time', 'Tokens']) await tab.getByText(title, {exact: true}).last().waitFor();
      assert.equal(await tab.getByRole('link', {name: /the examples$/}).count(), 0);
    }));
}

test('Stats: at 320 px every word of the card’s two switches stands whole', () =>
  hub.open('#tab=stats&token=good', {viewport: {width: 320, height: 568}, hasTouch: true, isMobile: true}, async tab => {
    await tab.locator('[data-square]').first().waitFor();
    await tab.evaluate(() => document.fonts.ready);
    for (const name of [/^Work/, 'Asked', 'Tokens', 'Disk', 'By team', 'By project']) {
      // A cut word is an ellipsis: some part of the button is wider inside than it shows.
      const cut = await tab.getByRole('radio', {name}).evaluate(node => [node, ...node.querySelectorAll('*')].some(part => part.clientWidth > 0 && part.scrollWidth > part.clientWidth));
      assert.equal(cut, false, String(name));
    }
  }));

test('Stats: the squares are one tab stop, the arrows go between them, and none is kept', () =>
  hub.open('#tab=stats&token=good', {viewport: {width: 1440, height: 900}}, async tab => {
    const squares = tab.locator('[data-square]');
    await squares.first().waitFor();
    assert.equal(await tab.locator('[data-square][tabindex="0"]').count(), 1);
    await squares.first().focus();
    await tab.keyboard.press('ArrowRight');
    assert.equal(await squares.nth(1).evaluate(node => node === document.activeElement), true);
    assert.match((await squares.nth(1).getAttribute('aria-label'))!, /recipes-.+ #\d+/);
    assert.equal(await tab.locator('[data-square][tabindex="0"]').count(), 1);
    await tab.getByRole('group', {name: /^16 Mar: app-lead \d+/}).waitFor();
    const stored = await tab.evaluate(() => Object.entries(localStorage).map(([key, value]) => `${key} ${value}`).join('\n'));
    assert.doesNotMatch(stored, /did\/field|Scale the servings|grocery list|Offline recipes/);
  }));

test('Stats: a day before the disk was measured is not shown as nothing cleared', () =>
  late.open('#tab=stats&token=good', {viewport: {width: 1440, height: 900}}, async tab => {
    await tab.getByRole('radio', {name: 'Disk'}).click();
    await tab.getByText(/^Counted since 20 Mar\. One square is 1 GB\./).waitFor();
    assert.equal(await tab.getByRole('group', {name: /^(today|\d+ Mar): /}).count(), 3);
    assert.equal(await tab.getByText('0 GB').count(), 0);
    assert.match(await tab.getByRole('group', {name: 'Space freed'}).innerText(), /GB since 20 March/);
  }));

for (const width of [390, 1440]) {
  test(`Stats: a team's price is in its hover alone, at ${width} px`, () =>
    hub.open('#tab=stats&token=good', {viewport: {width, height: 900}, hasTouch: width < 640, isMobile: width < 640}, async tab => {
      await tab.getByRole('radio', {name: 'Tokens'}).click();
      const chip = tab.getByRole('button', {name: /^app-lead/});
      assert.doesNotMatch(await chip.innerText(), /\$/);
      await (width < 640 ? chip.tap() : chip.hover());
      await tab.getByRole('status').filter({hasText: /In all.*\$/s}).waitFor();
    }));
}

test('Stats: a tap on a phone says what the square is, with a link', () =>
  hub.open('#tab=stats&token=good', {viewport: {width: 390, height: 844}, hasTouch: true, isMobile: true}, async tab => {
    await tab.locator('[data-square]').first().tap();
    const panel = tab.getByRole('dialog', {name: 'The square'});
    await panel.getByRole('link', {name: 'Open'}).waitFor();
    await panel.getByRole('button', {name: 'Close'}).tap();
    assert.equal(await panel.count(), 0);
  }));

test('Stats: a hub with no /did/field is older, one that fails is not', async () => {
  await older.open('#tab=stats&token=good', {}, async tab => {
    await tab.getByText('This hub is older than this page. Update it to see what the fleet did.').waitFor();
  }, /status of 404/);
  await older.open('#tab=board&token=good', {}, async tab => {
    await tab.route('**/did/field', route => route.fulfill({status: 500, json: {error: 'the log cannot be read'}}));
    await tab.goto(tab.url().replace(/#.*/, '#stats'));
    await tab.getByText('The hub says: the log cannot be read. Asking again.').waitFor();
  }, /status of (404|500)/);
});

test('Stats: with no squares nothing says to point at one', () =>
  bare.open('#tab=stats&token=good', {}, async tab => {
    await tab.getByText(/One square is one change\./).waitFor();
    assert.equal(await tab.getByText(/Point at one|Tap one/).count(), 0);
  }));

// A hub that has the squares and not yet the counts, and one on its first day.
const uncounted = fakeHub(path => ({'/board': BOARD, '/did': {}, '/did/names': namesOf(), '/did/field': fieldOf(), '/disk': diskOf()})[path], {now: Date.parse(`${TODAY}T18:00:00Z`)});

for (const width of [390, 1440]) {
  for (const colorScheme of ['light', 'dark'] as const) {
    test(`Stats: six boxes, each a link to its list, and nothing is cut, at ${width} px, ${colorScheme}`, () =>
      hub.open('#tab=stats&token=good', {viewport: {width, height: 900}, colorScheme}, async tab => {
        await tab.getByRole('group', {name: 'Time saved'}).waitFor();
        for (const [name, said] of [['Time saved', /about\s*3\s*hours/], ['Attention saved', /21\s*questions settled without you/], ['Space freed', /GB/],
          ['Work done', /84\s*tasks finished/], ['Your decisions', /12\s*about the product/], ['Goals', /1\s*reached\s*2 open/]] as const) {
          const box = tab.getByRole('group', {name, exact: true});
          assert.match(await box.innerText(), said);
          assert.equal(await box.getByRole('link').count(), 1);
        }
        assert.deepEqual(await overflow(tab), []);
      }));
  }
}

test('Stats: how the time is counted opens by mouse and by key, and Escape hides it', () =>
  hub.open('#tab=stats&token=good', {viewport: {width: 1440, height: 900}}, async tab => {
    const how = tab.getByRole('status').filter({hasText: /Our estimate, not measured.*76 tasks without a question to you.*2 min each.*194 min/s});
    await tab.getByRole('group', {name: 'Time saved'}).hover();
    await how.waitFor();
    await tab.mouse.move(5, 5);
    await how.waitFor({state: 'detached'});
    // The sign comes after its own box, before the next.
    await tab.getByRole('link', {name: 'Attention saved: show them by name'}).focus();
    await tab.keyboard.press('Shift+Tab');
    await how.waitFor();
    await tab.keyboard.press('Escape');
    await how.waitFor({state: 'detached'});
  }));

test('Stats: on a phone a tap on the sign says how it is counted, inside the window', () =>
  hub.open('#tab=stats&token=good', {viewport: {width: 390, height: 844}, hasTouch: true, isMobile: true}, async tab => {
    await tab.getByRole('button', {name: 'Your decisions: how we count this'}).tap();
    const how = tab.getByRole('status').filter({hasText: 'At least 12'});
    await how.waitFor();
    const at = (await how.boundingBox())!;
    assert.ok(at.x >= 0 && at.x + at.width <= 390, JSON.stringify(at));
  }));

test('Stats: a hub that does not count them yet shows its squares and no box', () =>
  uncounted.open('#tab=stats&token=good', {}, async tab => {
    await tab.locator('[data-square]').first().waitFor();
    assert.equal(await tab.getByRole('group', {name: /^(Time saved|Work done|Goals)$/}).count(), 0);
  }));

test('Stats: a hub that fails to count says so in a line, and its squares stand', () =>
  hub.open('#tab=board&token=good', {}, async tab => {
    await tab.route('**/did', route => route.fulfill({status: 500, json: {error: 'the log cannot be read'}}));
    await tab.goto(tab.url().replace(/#.*/, '#stats'));
    await tab.getByText('What use the fleet was cannot be said now. The hub says: the log cannot be read. Asking again.').waitFor();
    await tab.locator('[data-square]').first().waitFor();
    assert.equal(await tab.getByRole('group', {name: 'Work done'}).count(), 0);
  }, /status of 500/));

test('Stats: the boxes wait for the disk, so that none moves', () =>
  hub.open('#tab=board&token=good', {}, async tab => {
    let answer = () => {};
    const held = new Promise<void>(done => (answer = done));
    await tab.route('**/disk', async route => { await held; await route.fallback(); });
    await tab.goto(tab.url().replace(/#.*/, '#stats'));
    await tab.waitForResponse('**/did/field');
    await tab.waitForTimeout(200);
    assert.equal(await tab.getByRole('group', {name: 'Work done'}).count(), 0);
    answer();
    await tab.getByRole('group', {name: 'Space freed'}).waitFor();
  }));
