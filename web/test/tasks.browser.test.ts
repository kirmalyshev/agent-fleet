// The Tasks tab's order and filters, by mouse and keyboard, and their place in the address (#1749).
import assert from 'node:assert/strict';
import {test} from 'node:test';
import type {Page} from 'playwright';
import type {Board} from '../src/board.ts';
import {BOARD, TABLES} from './fixture.ts';
import {fakeHub, unfold} from './harness.ts';

const ago = (hours: number) => new Date(Date.now() - hours * 36e5).toISOString();
const amy = 'agent:studio/acme/amy';
const zoe = 'agent:studio/acme/zoe';
const board: Board = {
  ...TABLES,
  running_on: {[amy]: 'Claude Code · Opus 5.6'},
  state: {
    ...BOARD.state,
    agents: {[amy]: {state: 'working', host: 'studio', since: ago(1)}},
    tasks: {
      'task:shop/1': {phase: {kind: 'owned', owner: zoe, sub: 'working'}, since: ago(3), title: 'beta'},
      'task:shop/2': {phase: {kind: 'queued'}, since: ago(1), title: 'gamma'},
      'task:billing/3': {phase: {kind: 'owned', owner: amy, sub: 'input-required'}, since: ago(2), title: 'alpha'},
    } as Board['state']['tasks'],
  },
  task_window: {total: 3, shipped: 3},
};
const {open} = fakeHub(path => (path.startsWith('/board') ? board : undefined));
const held = {'task:shop/1': {kind: 'outside', who: 'Acme support', what: 'a key', timed: true, idle: true, holds: true}};
const {open: openWaiting} = fakeHub(path => (path.startsWith('/board') ? {...board, waits: held} : undefined));

/** The titles as the table has them, top to bottom. */
const titles = async (tab: Page) => (await tab.getByRole('table').getByRole('row').locator('td:nth-child(2)').allInnerTexts()).join(' ');
const reads = async (tab: Page, wanted: string) => {
  await tab.waitForFunction(w => [...document.querySelectorAll('tbody td:nth-child(2)')].map(cell => cell.textContent).join(' ') === w, wanted);
};
/** The address is written just after the rows are drawn. */
const addressed = async (tab: Page, wanted: string) => {
  await tab.waitForFunction(w => decodeURIComponent(location.hash) === w, wanted);
};
const header = (tab: Page, name: string) => tab.getByRole('columnheader').filter({hasText: name});
const wide = {viewport: {width: 1440, height: 900}};

test('the title is the second column, and each header sorts, again the other way round, also by keyboard', async () => {
  await open('#tab=tasks&token=good', wide, async tab => {
    await tab.getByRole('table').waitFor();
    assert.deepEqual(await tab.getByRole('columnheader').allInnerTexts(), ['Task', 'Title', 'State', 'Owner', 'Blockers', 'For']);
    // Its own order: the newest first.
    assert.equal(await titles(tab), 'gamma alpha beta');
    const press = async (name: string, up: string, down: string, key: string) => {
      const button = header(tab, name).getByRole('button');
      await button.click();
      await reads(tab, up);
      assert.equal(await header(tab, name).getAttribute('aria-sort'), 'ascending');
      await addressed(tab, `#tasks/sort=${key}`);
      await button.focus();
      await tab.keyboard.press('Enter');
      await reads(tab, down);
      assert.equal(await header(tab, name).getAttribute('aria-sort'), 'descending');
      // Astryx 0.7.36 names the button by its column; the direction is the header's `aria-sort`.
      await header(tab, name).getByRole('button', {name, exact: true}).waitFor();
      await addressed(tab, `#tasks/sort=-${key}`);
    };
    // The title's words and its arrow are one press, with one Tab stop (#2090).
    await header(tab, 'Title').getByText('Title', {exact: true}).click();
    await addressed(tab, '#tasks/sort=title');
    assert.equal(await header(tab, 'Title').locator('button, a, [tabindex]').count(), 1);
    await tab.getByRole('button', {name: 'Clear'}).click();
    await press('Title', 'alpha beta gamma', 'gamma beta alpha', 'title');
    await press('Task', 'alpha beta gamma', 'gamma beta alpha', 'id');
    await press('State', 'gamma beta alpha', 'alpha beta gamma', 'state');
    await press('Owner', 'alpha beta gamma', 'gamma beta alpha', 'owner');
    await press('For', 'gamma alpha beta', 'beta alpha gamma', 'since');
    await press('Blockers', 'gamma alpha beta', 'gamma alpha beta', 'blockers');
    assert.equal(await tab.locator('th[aria-sort]').count(), 1);
    await tab.getByRole('button', {name: 'Clear'}).click();
    await tab.locator('th[aria-sort]').waitFor({state: 'detached'});
    await addressed(tab, '#tasks');
  });
});

test('filters by state, owner and project, with a count and one press to clear, kept over a reload', async () => {
  await open('#tab=tasks&token=good', wide, async tab => {
    await reads(tab, 'gamma alpha beta');
    const pick = async (filter: string, option: string) => {
      await tab.getByRole('combobox', {name: filter}).click();
      await tab.getByRole('option', {name: option}).click();
      await tab.keyboard.press('Escape');
    };
    await pick('State', 'working');
    await reads(tab, 'beta');
    await tab.getByText('1 of 3 shown').waitFor();
    await addressed(tab, '#tasks/state=working');
    await tab.getByRole('button', {name: 'Clear', exact: true}).click();
    await reads(tab, 'gamma alpha beta');
    await pick('Owner', 'amy');
    await reads(tab, 'alpha');
    await addressed(tab, `#tasks/owner=${amy}`);
    await tab.getByRole('button', {name: 'Clear', exact: true}).click();
    await pick('Project', 'shop');
    await reads(tab, 'gamma beta');
    await header(tab, 'Title').getByRole('button').click();
    await tab.getByRole('textbox', {name: 'Filter'}).fill('a');
    await tab.getByRole('textbox', {name: 'Filter'}).pressSequentially('mm');
    await reads(tab, 'gamma');
    await addressed(tab, '#tasks/project=shop&q=amm&sort=title');
    // Typing fast loses no letter to the address it writes.
    assert.equal(await tab.getByRole('textbox', {name: 'Filter'}).inputValue(), 'amm');
    await tab.reload();
    await reads(tab, 'gamma');
    assert.equal(await tab.getByRole('textbox', {name: 'Filter'}).inputValue(), 'amm');
    assert.equal(await header(tab, 'Title').getAttribute('aria-sort'), 'ascending');
    await tab.getByRole('button', {name: 'Clear', exact: true}).click();
    await reads(tab, 'gamma alpha beta');
    assert.equal(await tab.getByRole('textbox', {name: 'Filter'}).inputValue(), '');
    await addressed(tab, '#tasks');
  });
});

test('a link opens filtered and ordered, and a text filter typed elsewhere joins the address', async () => {
  await open('#tasks/state=working&state=submitted&sort=title', wide, async tab => {
    // No token yet: sign in, and the address is still the link's.
    await tab.getByLabel(/token/i).fill('good');
    await tab.keyboard.press('Enter');
    await reads(tab, 'beta gamma');
    await tab.getByRole('link', {name: /^Agents\b/}).click();
    await tab.getByRole('heading', {level: 1, name: 'Agents'}).waitFor();
    await tab.getByRole('textbox', {name: 'Filter'}).fill('bet');
    await unfold(tab);
    await tab.getByRole('link', {name: /^Tasks\b/}).click();
    await reads(tab, 'beta');
    // The menu leads back to the view, with the filter typed meanwhile.
    await addressed(tab, '#tasks/state=working&state=submitted&q=bet&sort=title');
  });
});

test('nothing matching says so and can be cleared; a phone sorts by the title under Task, without scrolling sideways', async () => {
  await open('#tab=tasks&token=good', {viewport: {width: 390, height: 844}, hasTouch: true, isMobile: true}, async tab => {
    await tab.getByRole('table').waitFor();
    assert.ok((await header(tab, 'Task').boundingBox())!.height >= 44);
    await header(tab, 'Task').getByText('Task', {exact: true}).tap();
    await addressed(tab, '#tasks/sort=title');
    assert.ok(await tab.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await tab.getByRole('textbox', {name: 'Filter'}).fill('no such task');
    await tab.getByRole('heading', {name: 'Nothing open or recent matches'}).waitFor();
    await tab.getByText('0 of 3 shown').waitFor();
    await tab.getByRole('button', {name: 'Clear', exact: true}).click();
    await tab.getByRole('table').waitFor();
  });
});

test('going elsewhere with a new filter is not undone by the Tasks address', async () => {
  await open('#tab=tasks&token=good', wide, async tab => {
    await tab.getByRole('table').waitFor();
    // The command menu sets the filter and goes, both at once.
    await tab.keyboard.press('Control+k');
    await tab.getByPlaceholder('Go to a tab, an agent, a task or a question…').fill('amy');
    await tab.getByRole('option', {name: /amy/}).waitFor();
    await tab.keyboard.press('Enter');
    await tab.getByRole('heading', {level: 1, name: 'Agents'}).waitFor();
    await addressed(tab, '#agents');
  });
});

test('Enter pressed as soon as a result is on the screen takes it', async () => {
  await open('#tab=tasks&token=good', wide, async tab => {
    await tab.getByRole('table').waitFor();
    await tab.keyboard.press('Control+k');
    const field = tab.getByPlaceholder('Go to a tab, an agent, a task or a question…');
    await field.waitFor();
    // From inside the page: no round trip lets the menu catch up first (#1788).
    await tab.evaluate(() => {
      const watch = new MutationObserver(() => {
        if (![...document.querySelectorAll('dialog[open] [role=option]')].some(option => option.textContent!.startsWith('amy'))) return;
        watch.disconnect();
        document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', {key: 'Enter', bubbles: true, cancelable: true}));
      });
      watch.observe(document.body, {subtree: true, childList: true});
    });
    await field.fill('amy');
    await tab.getByRole('heading', {level: 1, name: 'Agents'}).waitFor({timeout: 10_000});
  });
});

test('a task in work that waits says for whom under its title, and reads waits', async () => {
  await openWaiting('#tab=tasks&token=good', wide, async tab => {
    await tab.getByText('Waits for Acme support, outside the fleet · no next look set · no agent works on it').waitFor();
    await tab.getByRole('row').getByText('waits', {exact: true}).waitFor();
  });
});

// #3258. The hub says the line; the page shows it wherever the agent is named, and none it was not given.
test('an agent\'s program and model stand under its name, on Agents and under a task, on a phone too and in light', async () => {
  for (const [hash, viewport, colorScheme] of [['agents', wide.viewport, 'dark'], ['agents', {width: 390, height: 800}, 'light'], ['tasks', wide.viewport, 'light']] as const) {
    await open(`#tab=${hash}&token=good`, {viewport, colorScheme}, async tab => {
      await tab.getByRole('table').first().waitFor();
      if (hash === 'tasks') {
        // Not in the row itself: Details says it of the agent that works.
        assert.equal(await tab.getByText(/Claude Code ·/).filter({visible: true}).count(), 0);
        await tab.getByText('Details', {exact: true}).first().click();
      }
      await tab.getByText(/Claude Code · Opus 5\.6/).filter({visible: true}).first().waitFor();
      assert.equal(await tab.getByText(/Claude Code ·/).filter({visible: true}).count(), 1);
    });
  }
});

test('a hub from before sends no line, and the page draws the names without one', async () => {
  delete board.running_on;
  await open('#tab=agents&token=good', wide, async tab => {
    await tab.getByRole('table').waitFor();
    await tab.getByRole('table').getByText('amy', {exact: true}).first().waitFor();
    assert.equal(await tab.getByText(/Claude Code/).count(), 0);
  });
});
