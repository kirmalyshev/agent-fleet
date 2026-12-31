import assert from 'node:assert/strict';
import {beforeEach, test} from 'node:test';
import {didOf, diskOf, fieldOf, namesOf} from './fieldFixture.ts';
import {ACROSS, acrossAt} from './acrossFixture.ts';
import {FLOW, NOW, rest, STATS} from './fleetFixture.ts';
import {cutTables, fakeHub, overflow, shortened, widen, unfold} from './harness.ts';
import type {Page} from 'playwright';

let data = rest();
const {open, asked} = fakeHub(path => ({'/board': data, '/stats': STATS, '/flow': FLOW, '/disk': diskOf(), '/did': didOf(), '/did/names': namesOf(), '/did/field': fieldOf()})[path], {now: NOW});
beforeEach(() => {
  data = rest();
  asked.length = 0;
});
const TABS = [
  ['resources', 'Resources', 'Capacity rules'],
  ['flow', 'Flow', 'PRs waiting for review'],
  ['doorbells', 'Doorbells', 'reminded more than once'],
  ['hosts', 'Hosts', 'write, median'],
] as const;

test('/stats and /flow are asked only by the tabs that show them, and once', () =>
  open('#token=good', {}, async tab => {
    await tab.getByRole('heading', {level: 1}).waitFor();
    assert.deepEqual(asked.filter(path => path !== '/board' && !path.startsWith('/board/app/')), []);
    await unfold(tab);
    for (const name of [/^Doorbells\b/, /^Hosts\b/, /^Doorbells\b/]) await tab.getByRole('link', {name}).click();
    await tab.getByText('time until an agent starts on a message, busy ones too').waitFor();
    assert.equal(asked.filter(path => path === '/stats').length, 1);
    assert.equal(asked.includes('/flow'), false);
    await unfold(tab);
    await tab.getByRole('link', {name: /^Flow\b/}).click();
    await tab.getByText('#13867').waitFor();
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

// Every tab with a `Sheet`, and a header each of its tables has. Nothing here reads the tab's own words.
const SHEETS = {
  worktrees: ['Unpushed', 'Last commit'],
  resources: ['Resource', 'Rule', 'Quota'],
  hosts: ['Up, memory'],
  flow: ['Why no reviewer'],
  doorbells: ['Sent', 'Waiting', 'Unread'],
};
for (const [hash, headers] of Object.entries(SHEETS)) {
  test(`#${hash}: on a phone no header or name is cut off, in a wider font too`, () =>
    open(`#tab=${hash}&token=good`, {viewport: {width: 390, height: 844}}, async tab => {
      for (const name of headers) await tab.getByRole('columnheader', {name, exact: true}).first().waitFor();
      // A folded table is built only when it is opened.
      if (hash === 'worktrees') {
        await tab.getByRole('button', {name: /quiet worktree/}).click();
        await tab.getByRole('table').nth(1).waitFor();
      }
      await widen(tab);
      assert.deepEqual(await tab.evaluate(shortened), []);
    }));
}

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

test('the heavy queue names each job, and a waiting agent shows its place (#2598)', () =>
  open('#tab=resources&token=good', {viewport: {width: 1440, height: 1100}}, async tab => {
    const idle = 'agent:studio/storefront/payments-reviewer';
    const since = new Date(NOW - 180_000).toISOString();
    const job = (pid: number, scope: string, agent?: string) => ({pid, since, agent, scope});
    data.heavy = [{
      host: 'studio', count: 21, oldest_only: false,
      running: [job(1, 'cargo test', 'agent:studio/storefront/checkout-implementer-with-a-very-long-name'), job(2, 'bun run build', 'agent:mini/unplaced/export-helper'), job(3, 'cargo clippy')],
      waiting: Array.from({length: 12}, (_, i) => job(10 + i, 'cargo test', i === 2 ? idle : undefined)),
      next: 'The next one starts when the machine is less busy: load 2.41 a core now, under 2.00 needed.',
    }];
    await tab.reload();
    await tab.getByRole('heading', {name: 'Big jobs'}).waitFor();
    await tab.getByText('studio: 21 run, 12 wait for the machine').waitFor();
    await tab.getByText('and 18 more run').waitFor();
    await tab.getByText('under 2.00 needed').waitFor();
    await tab.getByText('and 7 more wait').waitFor();
    assert.equal(await tab.getByText('waits, place 6 of 12').count(), 0);
    await tab.getByText('no agent (process 10)').waitFor();
    await tab.getByText('waits, place 3 of 12').waitFor();
    // A filter keeps the jobs that match, with their places; the machine's name keeps them all.
    const filter = tab.getByPlaceholder('Filter');
    await filter.fill('payments-reviewer');
    await tab.getByText('waits, place 3 of 12').waitFor();
    assert.equal(await tab.getByText(/^waits, place/).count(), 1);
    assert.equal(await tab.getByText('bun run build').count(), 0);
    await filter.fill('studio');
    await tab.getByText('waits, place 12 of 12').waitFor();
    await tab.getByText('bun run build').waitFor();
    await filter.fill('');
    await tab.getByRole('link', {name: /^Agents\b/}).click();
    await tab.getByText('waits for the machine, place 3 of 12').waitFor();
    await unfold(tab);
    await tab.getByRole('link', {name: /^Tree\b/}).click();
    await tab.getByRole('heading', {level: 1}).waitFor();
    data.heavy = [];
    await unfold(tab);
    await tab.getByRole('link', {name: /^Resources\b/}).click();
    await tab.reload();
    await tab.getByRole('heading', {name: 'Capacity rules'}).waitFor();
    assert.equal(await tab.getByRole('heading', {name: 'Big jobs'}).count(), 0);
  }));

for (const width of [390, 1440]) {
  test(`Hosts: each machine's agent programs stand under their source at ${width} px`, () =>
    open('#tab=hosts&token=good', {viewport: {width, height: 900}}, async tab => {
      assert.equal(await tab.getByRole('heading', {name: 'Agent programs'}).getAttribute('aria-level'), '2');
      await tab.getByText('What the fleet knows how to run on each machine. Whether it is installed there is not shown.').waitFor();
      await tab.getByText('built in: claude, codex · shipped with the fleet: opencode · added on this machine: house-reviewer').waitFor();
      await tab.getByText('sent no list').waitFor();
      assert.deepEqual(await overflow(tab), []);
    }));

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

const field = (tab: Page) => tab.getByRole('radiogroup', {name: 'What is counted'});

const keptAnswers = (tab: Page) => tab.evaluate(() => Object.keys(localStorage).filter(key => key.startsWith('agent-fleet-answer ')));
const keep = (tab: Page) => tab.evaluate(() => localStorage.setItem('agent-fleet-answer /x', '{}'));

test('signing out, a refused token and a sign-out in another tab remove every kept answer', () =>
  open('#tab=stats&token=good', {}, async tab => {
    await field(tab).waitFor();
    assert.ok((await keptAnswers(tab)).includes('agent-fleet-answer /disk'));
    await tab.getByRole('button', {name: 'Sign out'}).click();
    await tab.getByLabel('Hub token').waitFor();
    assert.deepEqual(await keptAnswers(tab), []);

    await keep(tab);
    // This hub takes any token, so it is told to refuse one.
    await tab.route('**/*', route => (route.request().headers().authorization === 'Bearer bad' ? route.fulfill({status: 401}) : route.fallback()));
    await tab.getByLabel('Hub token').fill('bad');
    await tab.getByLabel('Hub token').press('Enter');
    await tab.getByText('The hub refused this token.').first().waitFor();
    assert.deepEqual(await keptAnswers(tab), []);

    await tab.getByLabel('Hub token').fill('good');
    await tab.getByRole('button', {name: 'Open the board'}).click();
    await field(tab).waitFor();
    const other = await tab.context().newPage();
    await other.goto(tab.url());
    await other.getByRole('button', {name: 'Sign out'}).click();
    await tab.getByLabel('Hub token').waitFor();
    assert.deepEqual(await keptAnswers(tab), []);
  }, /401/));

test('a kept answer that this page cannot draw breaks one load, not the next', () =>
  open('#tab=stats&token=good', {}, async tab => {
    await field(tab).waitFor();
    await tab.evaluate(() => localStorage.setItem('agent-fleet-answer /disk', '{"data":{"measured":{"cuts":{}}},"at":1}'));
    // The hub's answer comes after the kept one was drawn, as on a slow hub.
    await tab.route('**/disk', () => {});
    const broke = tab.waitForEvent('pageerror');
    await tab.reload();
    await broke;
    await tab.unroute('**/disk');
    await tab.reload();
    await field(tab).waitFor();
  }, /./));

test('a linked fleet stands on Doorbells before a first message has crossed', () => {
  data = rest();
  data.state.peer_tells = {};
  data.peers = [{name: 'garage', connected: true}];
  return open('#tab=doorbells&token=good', {viewport: {width: 390, height: 844}}, async tab => {
    await tab.getByRole('heading', {name: 'Other fleets'}).waitFor();
    await tab.getByText('Messages to and from another fleet. No message yet.', {exact: true}).waitFor();
    await tab.getByText('garage: connected', {exact: true}).waitFor();
    assert.equal(await tab.getByText('Older messages are in', {exact: false}).count(), 0);
    assert.deepEqual(await overflow(tab), []);
    if (process.env.ACROSS_PICTURES) await tab.screenshot({path: `${process.env.ACROSS_PICTURES}/empty-390.png`});
  });
});

for (const width of [390, 1440]) {
  test(`messages with another fleet stand on top of Doorbells and nothing runs over at ${width} px`, () => {
    data = rest();
    data.state.peer_tells = ACROSS;
    data.peers = [{name: 'garage', connected: false, since: acrossAt(30)}];
    return open('#tab=doorbells&token=good', {viewport: {width, height: width === 390 ? 1100 : 900}}, async tab => {
      await tab.getByRole('heading', {name: 'Other fleets'}).waitFor();
      await tab.getByText('2 questions wait for an answer, 1 did not arrive.', {exact: false}).waitFor();
      await tab.getByText('garage: not connected since', {exact: false}).waitFor();
      await tab.getByText('time until an agent starts on a message, busy ones too').waitFor();
      // The words of the other fleet are never a link.
      assert.equal(await tab.getByRole('link', {name: /example\.com/}).count(), 0);
      assert.deepEqual(await overflow(tab), []);
      assert.equal(await tab.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
      if (width > 390) assert.equal(await tab.evaluate(cutTables), 0);
      if (process.env.ACROSS_PICTURES) await tab.screenshot({path: `${process.env.ACROSS_PICTURES}/page-${width}.png`});
    });
  });
}
