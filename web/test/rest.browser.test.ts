import assert from 'node:assert/strict';
import {beforeEach, test} from 'node:test';
import type {Did} from '../src/did.ts';
import {didOfDays} from './didFixture.ts';
import {DISK, FLOW, NOW, rest, STATS} from './fleetFixture.ts';
import {cutTables, fakeHub, overflow, shortened, widen} from './harness.ts';
import type {Page} from 'playwright';
import {size} from '../src/freed.ts';

let data = rest();
// `undefined`: a hub from before, with no `/did`.
let did: Did | undefined = didOfDays();
const {open, asked} = fakeHub(path => ({'/board': data, '/stats': STATS, '/flow': FLOW, '/disk': DISK, '/did': did})[path], {now: NOW});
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
    assert.deepEqual(asked.filter(path => path !== '/board' && !path.startsWith('/board/app/')), []);
    for (const name of [/^Doorbells\b/, /^Hosts\b/, /^Doorbells\b/]) await tab.getByRole('link', {name}).click();
    await tab.getByText('send → working, median').waitFor();
    assert.equal(asked.filter(path => path === '/stats').length, 1);
    assert.equal(asked.includes('/flow'), false);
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
    await tab.getByRole('link', {name: /^Agents\b/}).click();
    await tab.getByText('waits for the machine, place 3 of 12').waitFor();
    await tab.getByRole('link', {name: /^Tree\b/}).click();
    await tab.getByRole('heading', {level: 1}).waitFor();
    data.heavy = [];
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

const card = (tab: Page) => tab.getByRole('heading', {name: 'Disk space cleared'});

test('the card gives the total, the split by repository, kind and machine, and the days', () =>
  open('#tab=stats&token=good', {}, async tab => {
    await card(tab).waitFor();
    await tab.getByText(size(DISK.measured.total), {exact: true}).waitFor();
    await tab.getByText('cleared on 2 machines, measured since', {exact: false}).waitFor();
    await tab.getByRole('button', {name: /^storefront/}).waitFor();
    await tab.getByRole('radio', {name: 'Kind of data'}).click();
    await tab.getByRole('button', {name: /^Removed worktrees/}).waitFor();
    await tab.getByRole('button', {name: /^Not recorded/}).waitFor();
    await tab.getByRole('radio', {name: 'Machine'}).click();
    await tab.getByRole('button', {name: /^mini/}).waitFor();
    await tab.getByRole('group', {name: /^Freed a day/}).waitFor();
    await tab.getByText(`${size(DISK.measured.per_cleanup)} per cleanup`).waitFor();
    await tab.getByRole('table', {name: 'Disk space cleared by day (UTC)'}).waitFor();
  }));

test('a row and a day show their details on hover, and dim the other groups', () =>
  open('#tab=stats&token=good', {}, async tab => {
    const tip = tab.getByRole('status').filter({hasText: 'Cleanups'});
    const payments = tab.getByRole('button', {name: /^payments/});
    await payments.hover();
    await tip.filter({hasText: 'Best day'}).waitFor();
    assert.equal(await tab.getByRole('button', {name: /^storefront/}).evaluate(n => n.style.opacity), '0.22');
    assert.equal(await payments.evaluate(n => n.style.opacity), '1');
    await tab.getByRole('button', {name: /^docs-site/}).hover();
    await tip.filter({hasText: 'docs-site'}).waitFor();
    await tab.getByRole('group', {name: /^Freed a day/}).getByRole('button').first().hover();
    await tip.filter({hasText: '9.0 GB'}).waitFor();
    await tab.mouse.move(1, 1);
    await tip.waitFor({state: 'hidden'});
  }));

test('the keyboard shows a day, the arrows go to the next, and Escape hides it', () =>
  open('#tab=stats&token=good', {}, async tab => {
    const days = tab.getByRole('group', {name: /^Freed a day/}).getByRole('button');
    await days.last().focus();
    await tab.keyboard.press('ArrowLeft');
    const tip = tab.getByRole('status').filter({hasText: 'Cleanups'});
    await tip.filter({hasText: '12 GB'}).waitFor();
    assert.equal(await days.nth((await days.count()) - 2).getAttribute('tabindex'), '0');
    await tab.keyboard.press('Escape');
    await tip.waitFor({state: 'hidden'});
  }));

test('a tap shows the details', () =>
  open('#tab=stats&token=good', {viewport: {width: 390, height: 844}, hasTouch: true, isMobile: true}, async tab => {
    await tab.getByRole('button', {name: /^payments/}).tap();
    await tab.getByRole('status').filter({hasText: 'Best day'}).waitFor();
  }));

for (const width of [390, 2560])
  test(`the card stays inside the window at ${width} px, its details too`, () =>
    open('#tab=stats&token=good', {viewport: {width, height: 900}}, async tab => {
      await tab.getByRole('button', {name: /^storefront/}).hover();
      const box = (await tab.getByRole('status').filter({hasText: 'Best day'}).boundingBox())!;
      assert.ok(box.x >= 0 && box.x + box.width <= width);
      assert.deepEqual(await overflow(tab), []);
      assert.deepEqual(await tab.evaluate(shortened), []);
    }));

test('a log with nothing freed shows no card', async () => {
  const kept = {...DISK};
  Object.assign(DISK, {since: null, cleanups: 0, measured: {...kept.measured, since: null, cuts: []}});
  try {
    await open('#tab=stats&token=good', {}, async tab => {
      await tab.getByRole('heading', {name: 'What the fleet did'}).waitFor();
      assert.equal(await card(tab).count(), 0);
    });
  } finally {
    Object.assign(DISK, kept);
  }
});

test('on a phone the switch has its short names, whole in a wider font too', () =>
  open('#tab=stats&token=good', {viewport: {width: 320, height: 900}}, async tab => {
    await tab.getByRole('radio', {name: 'Kind', exact: true}).click();
    await tab.getByRole('button', {name: /^Removed worktrees/}).waitFor();
    await tab.evaluate(() => { for (const n of document.querySelectorAll<HTMLElement>('[role=radio]')) n.style.letterSpacing = '0.12em'; });
    assert.deepEqual(await tab.evaluate(shortened), []);
  }));

test('the filter by time goes for the whole card and is kept, and only measured sizes are on it', async () => {
  const kept = {...DISK};
  const day = new Date(NOW - 99 * 86_400_000).toISOString().slice(0, 10);
  const old = {day, host: 'studio', repo: 'storefront', swept: false, bytes: 500e9, cleanups: 1, largest: 500e9};
  const measured = {...kept.measured, since: `${day}T09:00:00Z`, cuts: [...kept.measured.cuts!, old]};
  const total = measured.cuts.reduce((n, c) => n + c.bytes, 0);
  Object.assign(DISK, {
    since: new Date(NOW - 120 * 86_400_000).toISOString(), cleanups: 999, measured,
    mac_cleanups: {[day]: 4, [new Date(NOW).toISOString().slice(0, 10)]: 1},
  });
  try {
    await open('#tab=stats&token=good', {}, async tab => {
      const radio = (name: string) => tab.getByRole('radio', {name, exact: true});
      // All time first: 100 days, so weeks.
      await tab.getByText(size(total), {exact: true}).waitFor();
      await tab.getByText(/, measured since \d+ \w+$/).waitFor();
      const rest = tab.getByText(new RegExp(`^999 cleanups since \\d+ \\w+: ${measured.cleanups} with a measured size, 5 on a Mac, where sizes cannot be measured yet, ${999 - 5 - measured.cleanups} not measured exactly\\. Only the first are counted here\\.$`));
      await rest.waitFor();
      assert.equal(await radio('All time').getAttribute('aria-checked'), 'true');
      await tab.getByRole('group', {name: /^Freed a week/}).waitFor();
      assert.equal(await tab.getByText(/up to|of it exact/).count(), 0);
      await radio('30 days').click();
      const days = tab.getByRole('group', {name: /^Freed a day/}).getByRole('button');
      await tab.getByText(size(total - 500e9), {exact: true}).waitFor();
      assert.equal(await days.count(), 30);
      // Of all time, whatever the period.
      await rest.waitFor();
      await radio('7 days').click();
      assert.equal(await days.count(), 7);
      await tab.getByText(/^cleared on .* in the last 7 days$/).waitFor();
      await tab.reload();
      await tab.getByText(/^cleared on .* in the last 7 days$/).waitFor();
      assert.equal(await radio('7 days').getAttribute('aria-checked'), 'true');
    });
  } finally {
    Object.assign(DISK, kept);
    delete DISK.mac_cleanups;
  }
});

test('the Stats tab starts with what the fleet did, over a period that is kept', () =>
  open('#tab=stats&token=good', {}, async tab => {
    await tab.getByRole('heading', {name: 'What the fleet did'}).waitFor();
    await tab.getByRole('heading', {name: 'PRs the fleet finished'}).waitFor();
    await tab.getByText('app-lead', {exact: true}).waitFor();
    await tab.getByText(/^For \d+ hours more the log does not say why\.$/).waitFor();
    await tab.getByText('merged in all the log').waitFor();
    await tab.getByText('you answered', {exact: true}).waitFor();
    await tab.getByText(/taken back before an answer · 2 open now$/).waitFor();
    await tab.getByRole('group', {name: /^PRs finished a week/}).waitFor();
    await tab.getByRole('radio', {name: '7 days', exact: true}).click();
    const days = tab.getByRole('group', {name: /^PRs finished a day/}).getByRole('button');
    assert.equal(await days.count(), 7);
    await days.last().focus();
    await tab.keyboard.press('ArrowLeft');
    await tab.getByRole('status').filter({hasText: 'recipes-app'}).waitFor();
    // The card: the list under it may name an agent.
    const card = tab.locator('div').filter({has: tab.getByRole('heading', {name: 'What the fleet did'})}).filter({hasText: "From the fleet's own log"}).filter({has: tab.locator('table')}).last();
    assert.ok(!(await card.innerText()).includes('agent:'));
    await tab.reload();
    await tab.getByText('merged in the last 7 days').waitFor();
  }));

test('a hub from before: no card without `/did`, and no waiting rows without the day they count from', async () => {
  const older = didOfDays();
  delete older.since.waiting;
  delete older.waits;
  delete older.answers;
  try {
    did = older;
    await open('#tab=stats&token=good', {}, async tab => {
      await tab.getByRole('heading', {name: 'What the fleet did'}).waitFor();
      assert.equal(await tab.getByRole('heading', {name: 'Time lost waiting'}).count(), 0);
      await tab.getByText('cards raised', {exact: true}).waitFor();
    });
    did = undefined;
    // The page keeps no answer of a load before.
    await open('#tab=stats&token=good', {}, async tab => {
      await tab.getByText('This hub does not say what the fleet did.').waitFor();
      assert.equal(await tab.getByRole('heading', {name: 'What the fleet did'}).count(), 0);
    }, /404/);
  } finally {
    did = didOfDays();
  }
});

test('each card is drawn when its own answer is there, and a reload starts from the last numbers', () =>
  open('#tab=stats&token=good', {}, async tab => {
    let answer = () => {};
    const held = new Promise<void>(done => (answer = done));
    await tab.route('**/did', async route => {
      await held;
      await route.continue();
    });
    await tab.evaluate(() => localStorage.removeItem('agent-fleet-answer /did'));
    await tab.reload();
    await tab.getByText('Reading the log…').waitFor();
    await card(tab).waitFor();
    answer();
    await tab.getByRole('heading', {name: 'What the fleet did'}).waitFor();
    await tab.unroute('**/did');
    await tab.route('**/did', () => {});
    await tab.reload();
    await tab.getByRole('heading', {name: 'What the fleet did'}).waitFor();
    // The other cards may still be old too.
    await tab.getByText(/^Numbers of .+, reading the new ones…$/).first().waitFor();
  }));

const keptAnswers = (tab: Page) => tab.evaluate(() => Object.keys(localStorage).filter(key => key.startsWith('agent-fleet-answer ')));
const keep = (tab: Page) => tab.evaluate(() => localStorage.setItem('agent-fleet-answer /x', '{}'));

test('signing out, a refused token and a sign-out in another tab remove every kept answer', () =>
  open('#tab=stats&token=good', {}, async tab => {
    await card(tab).waitFor();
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
    await card(tab).waitFor();
    const other = await tab.context().newPage();
    await other.goto(tab.url());
    await other.getByRole('button', {name: 'Sign out'}).click();
    await tab.getByLabel('Hub token').waitFor();
    assert.deepEqual(await keptAnswers(tab), []);
  }, /401/));

test('a kept answer that this page cannot draw breaks one load, not the next', () =>
  open('#tab=stats&token=good', {}, async tab => {
    await card(tab).waitFor();
    await tab.evaluate(() => localStorage.setItem('agent-fleet-answer /did', '{"data":{},"at":1}'));
    const broke = tab.waitForEvent('pageerror');
    await tab.reload();
    await broke;
    await tab.reload();
    await tab.getByRole('heading', {name: 'What the fleet did'}).waitFor();
  }, /./));

test('a period says its length only once all of it is measured', () =>
  // The fixture's log is measured since 16 days ago.
  open('#tab=stats&token=good', {}, async tab => {
    await tab.getByRole('radio', {name: '30 days', exact: true}).click();
    await tab.getByText(/^cleared on 2 machines, measured since \d+ \w+$/).waitFor();
    await tab.getByRole('radio', {name: '7 days', exact: true}).click();
    await tab.getByText('cleared on 2 machines in the last 7 days', {exact: true}).waitFor();
  }));
