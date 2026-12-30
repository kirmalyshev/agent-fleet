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
      assert.equal(await tab.getByRole('group', {name: /^(today|\d+ (Feb|Mar)): /}).count(), 22, 'changes are held since 1 March');
      const rows = await tab.getByRole('row').getByRole('rowheader').allInnerTexts();
      assert.deepEqual([rows.length, rows[0]], [22, '1 Mar 2026'], 'the table for screen readers begins there too');
      await tab.getByText(/^Counted since 1 Mar\./).waitFor();
      assert.equal(await tab.getByRole('link', {name: /that asked you$/}).count(), 0);
      assert.deepEqual(await overflow(tab), []);
      await tab.getByRole('radio', {name: 'All', exact: true}).click();
      await work.getByText('702').waitFor();
      await tab.getByText('Since 5 January').waitFor();
      await tab.getByText('The squares and the three boxes under them show the last 30 days.').waitFor();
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
      assert.equal(await tab.getByText(/of all days|show the last/).count(), 0);
      // The list counts the days of the switch, the squares above it 30 at most: both say so.
      await tab.getByRole('radio', {name: 'All', exact: true}).click();
      await tab.getByRole('list', {name: 'The tasks that wrote the most tokens, of all days'}).waitFor();
      await tab.getByText('The squares and the three boxes under them show the last 30 days.').waitFor();
      assert.deepEqual(await overflow(tab), []);
      await tab.getByRole('radio', {name: '30 days'}).click();
      await list.waitFor();
      assert.equal(await tab.getByText(/of all days|show the last/).count(), 0);
      await tab.getByRole('radio', {name: /^Work/}).click();
      assert.equal(await list.count(), 0);
    }));
}

// The first hour of a fleet: nothing done; then one task. `/did/field` holds today alone.
const NONE = {all: 0, apart: 0};
const young = (tasks: number) => fakeHub(path => {
  const day = tasks ? TODAY : null;
  const period = {tasks, without_card: tasks, settled: NONE, sent_back: NONE, hung: NONE, handed: 0, closed: 0, folders: 0, goals_reached: 0, merged: 0, asked: 0, ...(tasks && {saved: {lines: [{what: 'task', n: 1, each: 2}], minutes: 2}})};
  return ({
    '/board': {...BOARD, findings: BOARD.findings.slice(0, 1)},
    '/did': {kinds: {goals_open: 0, since: {log: TODAY, tasks: day}, periods: [{...period, days: 7}, {...period, days: 30}, period]}},
    '/did/names': {lists: tasks ? {tasks: {n: 1, rows: [{id: 'task:a/1', at: `${TODAY}T09:00:00Z`, project: 'pantry', text: 'The first one'}]}} : {}},
    '/did/field': {...fieldOf(), changes: [], questions: [], firsts: [], since: {changes: null, questions: null, tokens: day}, tokens: {total: {output: 0}, cells: [], teams: [], projects: []}},
    '/disk': {},
  } as Record<string, unknown>)[path];
}, {now: Date.parse(`${TODAY}T18:00:00Z`)});
const before = young(0);
const first = young(1);

for (const [name, options] of [['390', phone], ['1440', wide]] as const) {
  test(`Stats: before the first task it says since when it counts and what was found, at ${name} px`, () =>
    before.open('#tab=stats&token=good', options, async tab => {
      await tab.getByRole('heading', {name: 'Nothing yet'}).waitFor();
      await tab.getByText('Counting since 22 March. The first finished task will stand here.').waitFor();
      assert.equal(await tab.getByRole('heading', {name: 'Day by day'}).count(), 0);
      assert.deepEqual(await overflow(tab), []);
      await tab.getByRole('link', {name: 'See it in Findings'}).click();
      await tab.getByRole('heading', {name: 'Findings', level: 1}).waitFor();
    }));

  test(`Stats: the first task has two boxes and its name, at ${name} px`, () =>
    first.open('#tab=stats&token=good', options, async tab => {
      await tab.getByText('The first one').waitFor();
      for (const box of ['Time saved', 'Work done']) assert.equal(await tab.getByRole('group', {name: box, exact: true}).count(), 1);
      for (const box of ['Attention saved', 'Space freed', 'Your decisions', 'Goals']) assert.equal(await tab.getByRole('group', {name: box, exact: true}).count(), 0);
      assert.equal(await tab.getByRole('heading', {name: 'Day by day'}).count(), 0);
      assert.deepEqual(await overflow(tab), []);
    }));
}

const sevenOnly = fakeHub(path => {
  const did = didOf();
  for (const period of did.kinds!.periods) delete period.merged;
  return ({'/board': BOARD, '/did': did, '/did/field': fieldOf(), '/did/names': namesOf(), '/disk': diskOf()} as Record<string, unknown>)[path];
}, {now: Date.parse(`${TODAY}T18:00:00Z`)});

test('Stats: a hub that counts seven days alone gets no switch of the days', () =>
  sevenOnly.open('#tab=stats&token=good', wide, async tab => {
    await tab.getByRole('group', {name: 'Work done'}).waitFor();
    assert.equal(await tab.getByRole('radio', {name: '30 days'}).count(), 0);
  }));
