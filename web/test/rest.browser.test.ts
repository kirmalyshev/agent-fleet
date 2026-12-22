import assert from 'node:assert/strict';
import {beforeEach, test} from 'node:test';
import {FLOW, rest, STATS} from './fleetFixture.ts';
import {cutTables, fakeHub, overflow, shortened} from './harness.ts';

let data = rest();
const {open, asked} = fakeHub(path => ({'/board': data, '/stats': STATS, '/flow': FLOW})[path]);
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
