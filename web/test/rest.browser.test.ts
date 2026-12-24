import assert from 'node:assert/strict';
import {beforeEach, test} from 'node:test';
import {DISK, FLOW, rest, STATS} from './fleetFixture.ts';
import {cutTables, fakeHub, overflow, shortened} from './harness.ts';

let data = rest();
const {open, asked} = fakeHub(path => ({'/board': data, '/stats': STATS, '/flow': FLOW, '/disk': DISK})[path]);
beforeEach(() => {
  data = rest();
  asked.length = 0;
});
const TABS = [
  ['resources', 'Resources', 'Capacity rules'],
  ['flow', 'Flow', 'PRs waiting for review'],
  ['doorbells', 'Doorbells', 'send → working, median'],
  ['hosts', 'Hosts', 'events in the log'],
] as const;

test('/stats and /flow are asked only by the tabs that show them, and once', () =>
  open('#token=good', {}, async tab => {
    await tab.getByRole('heading', {level: 1}).waitFor();
    assert.deepEqual(asked.filter(path => path !== '/board'), []);
    for (const name of [/^Doorbells\b/, /^Hosts\b/, /^Doorbells\b/]) await tab.getByRole('link', {name}).click();
    await tab.getByText('send → working, median').waitFor();
    assert.equal(asked.filter(path => path === '/stats').length, 1);
    assert.equal(asked.includes('/flow'), false);
    await tab.getByRole('link', {name: /^Flow\b/}).click();
    await tab.getByText('#431').waitFor();
    assert.equal(asked.filter(path => path === '/flow').length, 1);
  }));

for (const [hash, title, sign] of TABS) {
  test(`#${hash} is an address of its own`, () =>
    open(`#tab=${hash}&token=good`, {}, async tab => {
      await tab.getByRole('heading', {level: 1, name: title}).waitFor();
      await tab.getByText(sign).first().waitFor();
      assert.equal(new URL(tab.url()).hash, `#${hash}`);
    }));

  for (const width of [390, 1440, 2529]) {
    test(`${title}: nothing is cut off or runs over an edge at ${width} px`, () =>
      open(`#tab=${hash}&token=good`, {viewport: {width, height: 900}}, async tab => {
        await tab.getByText(sign).first().waitFor();
        assert.deepEqual(await overflow(tab), []);
        assert.deepEqual(await tab.evaluate(shortened), []);
        assert.equal(await tab.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
        // A phone scrolls inside a table; a desktop shows every column.
        if (width > 390) assert.equal(await tab.evaluate(cutTables), 0);
      }));
  }
}

const FIRST = {
  resources: ['Resource', 'Holder', 'Queue', 'Quota', 'Windows'],
  flow: ['PR', 'Waiting', 'Why no reviewer'],
  doorbells: ['Message', 'Waiting'],
  hosts: ['Host', 'Load, disk, report'],
};
for (const [hash, headers] of Object.entries(FIRST)) {
  test(`#${hash}: on a phone, what the tab is for shows without scrolling`, () =>
    open(`#tab=${hash}&token=good`, {viewport: {width: 390, height: 844}}, async tab => {
      for (const name of headers) {
        const header = tab.getByRole('columnheader', {name, exact: true}).first();
        await header.waitFor();
        const box = (await header.boundingBox())!;
        assert.ok(box.x + box.width <= 390, `${name} ends at ${box.x + box.width}`);
      }
    }));
}

test('on a phone the first message is in view, and the load is whole', async () => {
  for (const [hash, text] of [['doorbells', /^Which export format/], ['hosts', '21.0 / 19.0 / 12.0 · 8c']] as const) {
    await open(`#tab=${hash}&token=good`, {viewport: {width: 390, height: 844}}, async tab => {
      const seen = tab.getByText(text).filter({visible: true}).first();
      await seen.waitFor();
      const box = (await seen.boundingBox())!;
      assert.ok(box.x >= 0 && box.x + box.width <= 390, `${hash}: ends at ${box.x + box.width}`);
      assert.deepEqual(await tab.evaluate(shortened), []);
    });
  }
});

/** Where `name`, as drawn in a table, goes on to a new line: the text before each such place. */
const breaks = (name: string) => {
  const cell = [...document.querySelectorAll('td .astryx-text')].find(e => e.textContent!.includes(name) && (e as HTMLElement).offsetParent);
  if (!cell) return ['not drawn'];
  const chars: [Text, number][] = [];
  const walker = document.createTreeWalker(cell, NodeFilter.SHOW_TEXT);
  for (let node = walker.nextNode() as Text | null; node; node = walker.nextNode() as Text | null) {
    for (let i = 0; i < node.length; i++) chars.push([node, i]);
  }
  const top = ([node, i]: [Text, number]) => {
    const range = document.createRange();
    range.setStart(node, i);
    range.setEnd(node, i + 1);
    return range.getBoundingClientRect().top;
  };
  const from = cell.textContent!.indexOf(name);
  const own = chars.slice(from, from + name.length);
  return own.flatMap((char, i) => (i && top(char) > top(own[i - 1]) + 4 ? [name.slice(0, i)] : []));
};

const NAMES = [
  ['doorbells', 1440, ['northwind/shop-web#1242', 'DEADLETTER']],
  ['doorbells', 390, ['northwind/shop-web#1242', 'DEADLETTER']],
  ['resources', 390, ['lock:mini/browser', 'tower.local:agy', 's-4997', 's-5003']],
  ['hosts', 390, ['tower.local']],
] as const;
for (const [hash, width, names] of NAMES) {
  test(`#${hash} at ${width} px: a name breaks only after '/' or ':'`, () => {
    const {state} = data;
    Object.assign(state.mail.m1, {ref: 'northwind/shop-web#1242', kind: 'DEADLETTER'});
    Object.assign(state.resources, {'lock:mini/browser': {holder: {scope: 's-4997', pid: 7, since: new Date().toISOString()}, waiting: [{scope: 's-5003', pid: 8, since: new Date().toISOString()}]}});
    Object.assign((state.quotas ??= {}), {'tower.local:agy': {windows: [], read_at: new Date().toISOString()}});
    Object.assign(state.hosts, {'tower.local': {agents: 1, ts: new Date().toISOString(), disk_total: 5e11, disk_free: 2e11}});
    return open(`#tab=${hash}&token=good`, {viewport: {width, height: 900}}, async tab => {
      await tab.getByRole('table').first().waitFor();
      for (const name of names) {
        const cut = (await tab.evaluate(breaks, name)).filter(before => !/[/:]$/.test(before));
        assert.deepEqual(cut, [], `${name} is split`);
      }
    });
  });
}

for (const width of [390, 1440]) {
  test(`Hosts: a count opens from the keyboard and says what it is at ${width} px`, () =>
    open('#tab=hosts&token=good', {viewport: {width, height: 900}}, async tab => {
      // A tag that is a button: a finger's height on a phone, the tag's own elsewhere.
      const token = tab.locator('.astryx-token', {has: tab.getByRole('button', {name: '2 failed'})});
      assert.equal((await token.boundingBox())!.height, width === 390 ? 44 : 20);
      await tab.getByRole('button', {name: '2 failed'}).press('Enter');
      const dialog = tab.getByRole('dialog');
      await dialog.getByText('2 doorbells of 57 did not go through', {exact: false}).waitFor();
      await dialog.getByText('This host reports only the counts', {exact: false}).waitFor();
      assert.deepEqual(await overflow(tab), []);
      await tab.keyboard.press('Escape');
      await dialog.waitFor({state: 'hidden'});
    }));

  test(`Doorbells: a long tell folds after 3 lines and opens at ${width} px`, () => {
    data.state.mail.m2.text = 'The sandbox key arrived, and the run is queued. '.repeat(20);
    return open('#tab=doorbells&token=good', {viewport: {width, height: 900}}, async tab => {
      const tell = tab.getByRole('button', {name: /^The sandbox key arrived/}).filter({visible: true});
      const folded = (await tell.boundingBox())!.height;
      assert.equal(await tell.getAttribute('aria-expanded'), 'false');
      await tell.press('Enter');
      assert.equal(await tell.getAttribute('aria-expanded'), 'true');
      assert.ok((await tell.boundingBox())!.height > folded);
      assert.deepEqual(await overflow(tab), []);
      await tell.click();
      assert.equal(await tell.getAttribute('aria-expanded'), 'false');
    });
  });
}

test('the card gives the total, a column a day, and the days as a table', () =>
  open('#tab=hosts&token=good', {}, async tab => {
    await tab.getByRole('heading', {name: 'Disk space cleared'}).waitFor();
    await tab.getByText('312.4 GB', {exact: true}).waitFor();
    await tab.getByRole('group', {name: /^Freed a day/}).waitFor();
    await tab.getByText('per cleanup', {exact: true}).waitFor();
    await tab.getByRole('table', {name: 'Disk space cleared by day (UTC)'}).waitFor();
  }));

test('a log with nothing freed shows no card', async () => {
  const kept = DISK.since;
  DISK.since = null;
  try {
    await open('#tab=hosts&token=good', {}, async tab => {
      await tab.getByText('events in the log').waitFor();
      assert.equal(await tab.getByRole('heading', {name: 'Disk space cleared'}).count(), 0);
    });
  } finally {
    DISK.since = kept;
  }
});

test('a day shows its sizes on hover and on focus, and the arrows go from day to day', () =>
  open('#tab=hosts&token=good', {}, async tab => {
    const columns = tab.getByRole('group', {name: /^Freed a day/}).getByRole('img');
    const caption = tab.getByText(/^\d+ \w+ \d{4}: /);
    await columns.first().hover();
    await caption.filter({hasText: 'worktrees 9.0 GB'}).waitFor();
    await columns.last().focus();
    await caption.filter({hasText: 'worktrees 16.0 GB'}).waitFor();
    await tab.keyboard.press('ArrowLeft');
    await caption.filter({hasText: 'worktrees 12.0 GB'}).waitFor();
    assert.equal(await columns.nth((await columns.count()) - 2).getAttribute('tabindex'), '0');
  }));
