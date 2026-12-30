import assert from 'node:assert/strict';
import {test} from 'node:test';
import {DAYS, didOf, diskOf, fieldOf, MONTH, namesOf, sentBackOf, TODAY} from './fieldFixture.ts';
import {BOARD} from './fixture.ts';
import {fakeHub, overflow} from './harness.ts';

const now = Date.parse(`${TODAY}T18:00:00Z`);
const data = (path: string, days?: string | null) => ({'/board': BOARD, '/did': didOf(), '/did/field': fieldOf(days === '30' ? MONTH : DAYS), '/disk': diskOf()})[path];
const hub = fakeHub((path, query) => (path === '/did/names' ? namesOf(query?.get('list')) : path === '/did/sent-back' ? sentBackOf() : data(path, query?.get('days'))), {now});
// A hub from before the lists.
const older = fakeHub(path => data(path), {now});
const phone = {viewport: {width: 390, height: 844}, hasTouch: true, isMobile: true};
const wide = {viewport: {width: 1440, height: 900}};

for (const [name, options] of [['390', phone], ['1440', wide]] as const) {
  test(`Stats: every list opens whole and fits, at ${name} px`, () =>
    hub.open('#tab=stats&token=good', options, async tab => {
      const tasks = tab.getByRole('list', {name: 'Tasks finished'});
      await tasks.waitFor();
      assert.equal(await tasks.getByRole('listitem').count(), 3);
      assert.deepEqual(await overflow(tab), []);
      for (const [title, all, n] of [['Your decisions', 'All 12 decisions', 12], ['Tasks finished', 'All 84 tasks finished', 84], ['Agents’ folders cleaned up', 'All 35 agents’ folders cleaned up', 35], ['Questions settled by agents, not by you', 'All 21 questions and their answers', 21]] as const) {
        await tab.getByRole('link', {name: all}).click();
        const list = tab.getByRole('list', {name: title});
        await list.getByRole('listitem').nth(n - 1).waitFor();
        assert.equal(await list.getByRole('listitem').count(), n);
      }
      assert.deepEqual(await overflow(tab), []);
      await tab.getByRole('link', {name: 'The 8 that asked you'}).click();
      assert.equal(await tasks.getByRole('listitem').count(), 8);
      assert.equal(await tasks.getByText(/^asked you · /).count(), 8);
    }));

  test(`Stats: why a change was sent back is one press away, at ${name} px`, () =>
    hub.open('#tab=stats&token=good', options, async tab => {
      const back = tab.getByRole('list', {name: '52 of them first sent back by another agent'});
      await back.getByRole('link', {name: 'Why it was sent back'}).first().click();
      await back.getByText('The egg is right now, the zero is not.').waitFor();
      await back.getByText('app-lead, 2026-03-22 08:10').waitFor();
      assert.deepEqual(await overflow(tab), []);
    }));
}

test('Stats: a box leads to its list, the tokens to their view', () =>
  hub.open('#tab=stats&token=good', wide, async tab => {
    await tab.getByRole('link', {name: 'Attention saved: show them by name'}).click();
    const list = tab.getByRole('region', {name: 'Questions settled by agents, not by you'});
    assert.equal(await list.evaluate(node => node === document.activeElement), true);
    await tab.getByRole('link', {name: /tokens written$/}).click();
    assert.equal(await tab.getByRole('radio', {name: 'Tokens'}).isChecked(), true);
    assert.equal(await tab.getByRole('link', {name: /agents closed$/}).count(), 0);
  }));

test('Stats: a long question unfolds where it stands', () =>
  hub.open('#tab=stats&token=good', wide, async tab => {
    const answer = tab.getByRole('list', {name: 'Your decisions'}).getByRole('button', {name: /^Your answer: The two importers/});
    const before = (await answer.boundingBox())!.height;
    await answer.click();
    assert.ok((await answer.boundingBox())!.height > before);
  }));

test('Stats: nothing of the lists is kept in the browser', () =>
  hub.open('#tab=stats&token=good', wide, async tab => {
    await tab.getByRole('list', {name: 'Tasks finished'}).waitFor();
    assert.doesNotMatch(await tab.evaluate(() => JSON.stringify(localStorage)), /did\/names|grocery|importers/);
  }));

test('Stats: an older hub has no lists, and its boxes lead nowhere', () =>
  older.open('#tab=stats&token=good', wide, async tab => {
    await tab.getByRole('group', {name: 'Work done'}).waitFor();
    assert.equal(await tab.getByRole('link', {name: /show them by name$/}).count(), 0);
    assert.equal(await tab.getByRole('heading', {name: 'What was done, by name'}).count(), 0);
    assert.equal(await tab.getByText('What was done by name cannot be shown').count(), 0);
  }, /status of 404/));

test('Stats: a hub that cannot give the lists says so in a line, and the rest stands', () =>
  hub.open('#tab=board&token=good', wide, async tab => {
    await tab.route('**/did/names?*', route => route.fulfill({status: 500, json: {error: 'the log cannot be read'}}));
    await tab.goto(tab.url().replace(/#.*/, '#stats'));
    await tab.getByText('What was done by name cannot be shown now. The hub says: the log cannot be read. Asking again.').waitFor();
    await tab.getByRole('group', {name: 'Work done'}).waitFor();
    await tab.locator('[data-square]').first().waitFor();
    assert.equal(await tab.getByRole('link', {name: /show them by name$/}).count(), 0);
  }, /status of 500/));

for (const [name, options] of [['390', phone], ['1440', wide], ['1280', {viewport: {width: 1280, height: 900}}]] as const) {
  test(`Stats: 30 days and all of them fit, and the squares say what they show, at ${name} px`, () =>
    hub.open('#tab=stats&token=good', options, async tab => {
      const asked: string[] = [];
      tab.on('request', request => asked.push(request.url().replace(/^.*?(?=\/did)/, '')));
      const work = tab.getByRole('group', {name: 'Work done'});
      await tab.getByRole('radio', {name: '30 days'}).click();
      await work.getByText('310').waitFor();
      await tab.getByText('21 February to 22 March').waitFor();
      assert.equal(await tab.getByRole('group', {name: /^(today|\d+ (Feb|Mar)): /}).count(), 30);
      assert.deepEqual(await overflow(tab), []);
      await tab.getByRole('radio', {name: 'All', exact: true}).click();
      await work.getByText('702').waitFor();
      await tab.getByText('Since 5 January').waitFor();
      await tab.getByText('The squares and what stands under them show the last 30 days.').waitFor();
      assert.deepEqual(await overflow(tab), []);
      await tab.getByRole('link', {name: 'All 84 tasks finished'}).click();
      await tab.getByRole('list', {name: 'Tasks finished'}).getByRole('listitem').nth(83).waitFor();
      for (const path of ['/did/field?days=30', '/did/names?days=30', '/did/names', '/did/names?list=tasks']) assert.ok(asked.includes(path), `${path} in ${asked}`);
    }));
}

for (const [name, options] of [['390', phone], ['1440', wide]] as const) {
  test(`Stats: the view of the tokens names the tasks that wrote most, all of them on a press, at ${name} px`, () =>
    hub.open('#tab=stats&token=good', options, async tab => {
      await tab.getByRole('link', {name: '17M tokens written'}).click();
      const list = tab.getByRole('list', {name: 'The tasks that wrote the most tokens'});
      assert.equal(await list.getByRole('listitem').count(), 3);
      await list.getByText('2.4M, $12.40 · pantry').waitFor();
      await tab.getByRole('link', {name: /^All \d+ tasks$/}).click();
      await list.getByRole('listitem').nth(23).waitFor();
      assert.deepEqual(await overflow(tab), []);
      await tab.getByRole('radio', {name: /^Work/}).click();
      assert.equal(await list.count(), 0);
    }));
}
