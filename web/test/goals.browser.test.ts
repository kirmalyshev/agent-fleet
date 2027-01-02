// The Goals tab: the two lists and one goal, at a computer's and a phone's width (#2166).
import assert from 'node:assert/strict';
import {beforeEach, test} from 'node:test';
import type {Page} from 'playwright';
import type {Board} from '../src/board.ts';
import {BOARD} from './fixture.ts';
import {agent, change, CHECKOUT, closing, goalPage, WORDS, withGoals} from './goalsFixture.ts';
import {fakeHub, overflow, widen, unfold} from './harness.ts';

let board: Board = withGoals();
let page: unknown = goalPage();
let rules: unknown;
/** The panes the hub offers. */
const SEAT = {agent: agent('checkout-lead'), role: 'domain-lead', domain: 'storefront', host: 'studio', life: '1', state: 'working'};
let panes: object[] = [SEAT];
let proposals: unknown;
let ended: unknown;
const {open} = fakeHub((path, query) => {
  if (path === '/board') return board;
  if (path === '/board/goals/rules') return typeof rules === 'function' ? rules(query!.get('project')) : rules;
  if (path === '/board/goals/proposals') return proposals;
  if (path === '/board/goals/reached') return ended;
  if (path === '/board/goals/goal') return query?.get('id') === CHECKOUT ? page : undefined;
  if (path === '/board/panes') return {panes};
});
beforeEach(() => {
  panes = [SEAT];
  board = withGoals();
  page = goalPage();
});

const UNREAD = 'Who decides: these are the defaults. What a repository says itself is not read yet.';
const PHONE = {viewport: {width: 390, height: 844}, hasTouch: true, isMobile: true};
const COMPUTER = {viewport: {width: 1440, height: 900}};
const WIDTHS = [PHONE, COMPUTER];

const fits = async (tab: Page) => {
  assert.deepEqual(await overflow(tab), []);
  assert.equal(await tab.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
};
/** Presses that are lower than a finger needs. */
const small = (tab: Page) =>
  tab.evaluate(() =>
    [...document.querySelectorAll<HTMLElement>('[role=main] a, [role=main] button, [role=main] [role=radio]')]
      .map(node => ({node, box: node.getBoundingClientRect()}))
      // A list's row is pressed by the row, which is taller than the link inside it.
      .filter(({node, box}) => box.height > 0 && box.height < 43 && !node.closest('li') && !/opens in new tab/.test(node.textContent ?? ''))
      .map(({node}) => node.outerHTML.slice(0, 120)),
  );

for (const options of WIDTHS) {
  const {width} = options.viewport;
  test(`by project and by lead at ${width} px: every goal, its lead and what is wrong`, () =>
    open('#tab=goals&token=good', options, async tab => {
      await widen(tab);
      await tab.getByText('12 goals: 6 move, 4 wait for you, 2 stuck.').waitFor();
      for (const words of [WORDS, 'has not confirmed your last change yet', 'Nobody yet', 'Gone for 6h', 'Start it?']) await tab.getByText(words).first().waitFor();
      assert.equal(await tab.getByText('not checked against your change', {exact: false}).count(), 0);
      await fits(tab);
      await tab.getByRole('radio', {name: 'By lead'}).click();
      await tab.getByText('No goal, started 3h ago').waitFor();
      assert.match(tab.url(), /#goals\/leads$/);
      for (const {id} of withGoals().goals!.rows) await tab.locator(`[role=main] a[href="#goals/${id}"]`).first().waitFor();
      // A phone: the two that nobody answers for stand together, and a lead's row opens its pane.
      if (width === 390) {
        await tab.getByRole('heading', {name: 'Nobody answers for 2 goals'}).waitFor();
        assert.equal(await tab.getByText('Gone for 6h').count(), 1);
        await tab.getByRole('link', {name: /checkout-lead/}).and(tab.locator('[href^="#panes/"]')).waitFor();
        await tab.getByText('Open pane').waitFor();
        assert.deepEqual(await small(tab), []);
      }
      await fits(tab);
      if (width === 390) assert.deepEqual(await small(tab), []);
    }));

  test(`one goal at ${width} px: what waits, the lead, the tasks, and Back to its row`, () =>
    open('#tab=goals&token=good', options, async tab => {
      await widen(tab);
      await tab.getByRole('link', {name: new RegExp(WORDS)}).click();
      await tab.getByRole('heading', {name: WORDS}).waitFor();
      await tab.waitForFunction(() => document.activeElement?.textContent?.startsWith('A customer can pay'));
      for (const words of ['Check addresses in Ireland', 'Next: look at PR #221', 'Waits for you: 2 · 2 tasks run. The agent that asked is gone.', 'Also waits for you', '2 in work',  'What should the order button say?', 'Has not confirmed your last change yet: “two minutes” is now “a minute”.']) {
        await tab.getByText(words).first().waitFor();
      }
      // What waits for others is shown, with nothing to press.
      await tab.getByText('waits for the bank since', {exact: false}).waitFor();
      await tab.getByRole('heading', {name: 'Decisions'}).waitFor();
      // Each task once, where it stands: the one the question holds waits for you. Done ones are folded.
      await tab.getByRole('heading', {name: 'Where it stands'}).waitFor();
      for (const group of ['Waits for you 1', 'In work 2', 'Held 1', 'Not started 1']) await tab.getByRole('heading', {name: group}).waitFor();
      await tab.getByText('your choice: What should the order button say?').waitFor();
      await tab.getByText('order-button-words').waitFor();
      await tab.getByRole('link', {name: width === 390 ? 'Done 9 ›' : '6 more'}).click();
      if (width === 390) await tab.getByRole('link', {name: '6 more'}).click();
      await tab.getByText('Old checkout addresses lead to the new page').waitFor();
      // Every press is high enough for a finger: the lead's pane, the question's, the pull request's.
      if (width === 390) {
        await tab.getByRole('link', {name: 'Open pane'}).first().waitFor();
        assert.deepEqual(await small(tab), []);
      }
      await fits(tab);
      await tab.goBack();
      await tab.waitForFunction(words => document.activeElement?.closest('li, tr')?.textContent?.includes(words), WORDS);
    }));

  test(`a goal with only what a hub must send draws no empty block at ${width} px`, () => {
    const {id, project, phase, words, versions, counts} = goalPage();
    page = {id, project, phase, words, versions, waits: 0, counts, tasks: [], asks: [], forYou: [], others: [], decisions: [], decisionsAll: 0};
    return open(`#goals/${CHECKOUT}`, {...options, storageState: {cookies: [], origins: []}}, async tab => {
      await tab.getByLabel('Token').fill('good');
      await tab.keyboard.press('Enter');
      await tab.getByText('Nobody answers for this goal yet').waitFor();
      await tab.getByText('No lead yet.').waitFor();
      for (const absent of ['Waits for you 0', 'Also waits for you', 'Waits for others', 'Has not confirmed', 'Links 0']) assert.equal(await tab.getByText(absent).count(), 0);
      await fits(tab);
    });
  });
}

test('links: one row for each role, only web addresses, and "Add a link" only where the hub writes', () => {
  const link = (url: string, title?: string, role?: 'source' | 'related') => ({url, title, role});
  page = {...goalPage(), links: [link('https://example.com/87', 'GitHub #87'), link('https://example.com/214', 'Linear SHOP-214', 'source'), link('http://example.com/bare'), link('javascript:alert(1)', 'Never')]};
  return open('#tab=goals&token=good', COMPUTER, async tab => {
    await tab.getByRole('link', {name: new RegExp(WORDS)}).click();
    await tab.getByRole('heading', {name: 'Links 3'}).waitFor();
    const rows = await tab.locator('li', {has: tab.getByRole('link', {name: /GitHub|SHOP|bare/})}).allInnerTexts();
    assert.deepEqual(rows.map(r => r.split(/\s/)[0]), ['Source', 'Related']);
    assert.equal(await tab.getByText('Never').count(), 0);
    assert.equal(await tab.locator('a[href^="javascript"]').count(), 0);
    assert.equal(await tab.getByRole('button', {name: 'Add a link'}).count(), 0);
  });
});

for (const options of WIDTHS) {
  const {width} = options.viewport;
  test(`the "Add a link" window at ${width} px: a goal with no link offers it, and sends what was typed`, () => {
    page = {...goalPage(), writes: true};
    return open('#tab=goals&token=good', options, async tab => {
      const sent = await presses(tab);
      await tab.getByRole('link', {name: new RegExp(WORDS)}).click();
      await tab.getByRole('button', {name: 'Change', exact: true}).click();
      assert.equal(await tab.getByRole('heading', {name: 'Links 0'}).count(), 0);
      await tab.getByRole('menuitem', {name: 'Add a link'}).click();
      const window = tab.getByRole('dialog', {name: 'Add a link'});
      for (const words of ['Shown instead of the address', 'Where the goal comes from', 'Worth reading beside it']) await window.getByText(words).or(window.getByPlaceholder(words)).first().waitFor();
      assert.equal(await window.getByRole('button', {name: 'Add'}).isEnabled(), false);
      assert.equal(await window.getByRole('radio', {name: /^Related/}).isChecked(), true);
      await window.getByRole('textbox', {name: 'Link'}).fill('https://example.com/SHOP-214');
      await window.getByRole('radio', {name: /^Source/}).check();
      await window.getByRole('button', {name: 'Add'}).click();
      await window.waitFor({state: 'detached'});
      assert.deepEqual(sent[0], {do: 'link', goal: goalPage().id, url: 'https://example.com/SHOP-214', source: true});
      await fits(tab);
    });
  });
}

test('a question between the leads says where it stands', () => {
  const since = new Date(Date.now() - 14 * 60_000).toISOString();
  const ask = {by: agent('checkout-lead'), to: agent('shop-lead'), since};
  page = {
    ...goalPage(),
    steps: [{is: 'proposed', mark: 'done', by: agent('checkout-lead'), at: since}, {is: 'yes', mark: 'done'}, {is: 'open', mark: 'now'}, {is: 'close', mark: 'later'}],
    between: [{...ask, id: 'b1', question: 'Keep the old address form?', reminder: {read: new Date(Date.now() - 3 * 60_000).toISOString()}}, {...ask, id: 'b2', question: 'May two agents change the code?', escalated: true, silent: true}],
  };
  return open('#tab=goals&token=good', COMPUTER, async tab => {
    await tab.getByRole('link', {name: new RegExp(WORDS)}).click();
    await tab.getByText('What the agents wrote to each other: 2 messages', {exact: false}).click();
    await tab.getByRole('heading', {name: 'Questions between the leads 2'}).waitFor();
    for (const words of ['Now with the coordinator', 'shop-lead did not answer in time.', 'The leads settle these. You can step in.']) await tab.getByText(words).first().waitFor();
    await tab.getByRole('button', {name: 'Answer it yourself'}).first().click();
    await tab.getByText('Goes to checkout-lead, who asked. shop-lead is told, so the question is closed for it.').waitFor();
    await fits(tab);
  });
});

test('the rules of a repository offer no press while the switch is off, and each of them with it on', () => {
  const rows = [{decision: 'Money, new keys and access', who: 'You', source: 'Built in'}, {decision: 'What a user sees', who: 'You', source: 'Default'}];
  rules = {project: 'storefront', mode: {word: 'visible', from: 'yours'}, asked: 'leads', rows, writes: false};
  return open('#tab=goals&token=good', COMPUTER, async tab => {
    await tab.evaluate(() => void (location.hash = 'rules/storefront'));
    await tab.getByRole('heading', {name: 'storefront', exact: true}).waitFor();
    for (const words of ['The repository asks for “Leads decide”.', 'Ask me about what a user sees', 'Set in: Your settings', 'cannot be changed']) await tab.getByText(words).first().waitFor();
    assert.equal(await tab.getByRole('radio', {checked: true}).count(), 1);
    assert.equal(await tab.getByRole('radio').first().isDisabled(), true);
    assert.equal(await tab.getByRole('button', {name: /^(Change|Save|Allow it|Keep mine)$/}).count(), 0);
    await tab.getByText('That is softer than your setting, so yours holds.').waitFor();
    // A default is said nowhere, and there is no column for where a rule is set.
    assert.equal(await tab.getByText(/Default/).count(), 0);
    assert.equal(await tab.getByRole('columnheader', {name: 'Set in'}).count(), 0);
    await fits(tab);
    rules = {project: 'storefront', rows, writes: false};
    await tab.clock.runFor(11_000);
    await tab.getByRole('heading', {name: 'Who says yes to a merge'}).waitFor({state: 'detached'});
    rules = {project: 'storefront', asked: 'leads', rows, writes: true};
    await tab.clock.runFor(11_000);
    for (const name of ['Save', 'Allow it', 'Keep mine']) await tab.getByRole('button', {name, exact: true}).waitFor();
    assert.equal(await tab.getByRole('radio', {checked: true}).count(), 0);
    assert.equal(await tab.getByRole('radio').count(), 4);
  });
});

for (const options of WIDTHS) {
  const {width} = options.viewport;
  test(`Rules at ${width} px: every project on one table, the models once, and the way to one and back`, () => {
    const pr = {number: 142, url: 'https://example.com/o/storefront/pull/142', value: 'lead', is: 'open'};
    const rows = (deploy: object = {}) => [
      {decision: 'What a user sees', key: 'user_sees', who: 'You', source: 'Default'},
      {decision: 'Deploy, rollout', key: 'deploy', who: 'You', source: 'Default', ...deploy},
      {decision: 'Shared test server', key: 'test_server', who: 'Goal lead', source: 'Your settings'},
    ];
    const models = [{role: 'Project lead', model: 'Opus', key: 'project-lead'}, {role: 'Goal lead', model: 'Sonnet', key: 'goal-lead'}, {role: 'Implementer', model: 'The lead picks'}];
    const theirs = {role: 'Goal lead', model: 'Haiku', repo: {file: '.agent-fleet/fleet.toml', link: 'https://example.com/o/search/fleet.toml'}};
    rules = (project: string) =>
      project === 'storefront'
        ? {project, mode: {word: 'visible', from: 'yours'}, rows: rows({waits: pr}), models, projectLead: {agent: agent('checkout-lead')}, writes: false}
        : {project, mode: {word: 'never', from: 'yours'}, rows: rows(), models: [models[0], theirs, models[2]], projectLead: {agent: agent('search-lead'), gone: true}, writes: false};
    const names = board.goals!.projects.map(p => p.name);
    return open('#tab=goals&token=good', options, async tab => {
      await tab.route('**/board/goals/rules?project=' + names[1], route => route.fulfill({status: 409, json: {error: 'fleet.toml: expected a table'}}));
      await tab.evaluate(() => void (location.hash = 'rules'));
      await tab.getByRole('heading', {level: 1, name: 'Rules'}).waitFor();
      for (const words of ['You, for what a user sees', 'Cannot be read: fleet.toml: expected a table', 'Models, the same in every project', 'The lead picks', 'Always yours:']) await tab.getByText(words).first().waitFor();
      await tab.getByText(/Goal lead once #142/).waitFor();
      assert.equal(await tab.getByRole('link', {name: /^#142/}).getAttribute('href'), pr.url);
      // A role a repository sets itself is named under the block, not in it.
      if (names.length > 2) await tab.getByText(new RegExp(`${names[2]} sets Goal lead itself: Haiku, in`)).waitFor();
      assert.equal(await tab.getByText('Sonnet', {exact: true}).count(), 1);
      assert.equal(await tab.getByRole('button', {name: /^(Change|Open|Save)$/}).count(), 0);
      // The switch is off: no file is read, and the table and a project's screen say so.
      await tab.getByText(UNREAD).waitFor();
      // Above the table, which it speaks of.
      assert.ok((await tab.getByText(UNREAD).boundingBox())!.y < (await tab.getByRole('main').getByRole('link', {name: 'storefront', exact: true}).boundingBox())!.y);
      if (width === 390) assert.equal(await tab.getByRole('link', {name: /^More/}).getAttribute('aria-current'), 'true');
      await fits(tab);
      if (width === 390) assert.deepEqual(await small(tab), []);
      await tab.getByRole('main').getByRole('link', {name: 'storefront', exact: true}).click();
      await tab.getByRole('heading', {name: 'storefront', exact: true}).waitFor();
      assert.equal(await tab.getByText('Models, the same in every project').count(), 0);
      assert.equal(await tab.getByRole('link', {name: 'Decided so far'}).getAttribute('href'), '#goals/decisions/storefront/leads');
      assert.ok((await tab.getByText(UNREAD).boundingBox())!.y < (await tab.getByRole('heading', {name: 'Who decides what'}).boundingBox())!.y);
      await fits(tab);
      if (width === 390) await tab.getByRole('link', {name: 'Back to Rules'}).click();
      else await tab.getByRole('main').getByRole('link', {name: 'Rules', exact: true}).click();
      await tab.getByRole('heading', {level: 1, name: 'Rules'}).waitFor();
      // An address from before Rules had a tab of its own.
      await tab.evaluate(() => void (location.hash = 'goals/rules/storefront'));
      await tab.getByRole('heading', {name: 'storefront', exact: true}).waitFor();
      assert.match(tab.url(), /#rules\/storefront$/);
    }, /409/);
  });
}

test('a project that cannot be read keeps its reason while it is asked again', () => {
  const names = board.goals!.projects.map(p => p.name);
  let mode = 'visible';
  rules = (project: string) => ({project, mode: {word: mode, from: 'yours'}, rows: [], models: [], writes: true});
  return open('#tab=goals&token=good', COMPUTER, async tab => {
    let asked = 0;
    // Refused once; the next ask stays open.
    await tab.route('**/board/goals/rules?project=' + names[1], route => (asked++ ? undefined : route.fulfill({status: 409, json: {error: 'fleet.toml: expected a table'}})));
    await tab.evaluate(() => void (location.hash = 'rules'));
    await tab.getByText('Cannot be read: fleet.toml: expected a table').waitFor();
    mode = 'never';
    await tab.clock.runFor(21_000);
    await tab.getByText('People, not the fleet').first().waitFor();
    assert.equal(asked, 2);
    assert.equal(await tab.getByText('Cannot be read: fleet.toml: expected a table').count(), 1);
  }, /409/);
});

test('models that take two writes: a refused second says what was saved', () => {
  const names = board.goals!.projects.map(p => p.name);
  const lead = {role: 'Goal lead', model: 'Sonnet', key: 'goal-lead'};
  const reader = {role: 'Reviewer', model: 'Sonnet', key: 'reader'};
  const own = (of: typeof lead) => ({role: of.role, model: 'Haiku', repo: {file: '.agent-fleet/fleet.toml'}});
  rules = (project: string) => ({project, rows: [], writes: true, choices: [{class: 'strong', model: 'Opus'}, {class: 'medium', model: 'Sonnet'}], models: project === names[0] ? [lead, own(reader)] : [own(lead), reader]});
  return open('#tab=goals&token=good', COMPUTER, async tab => {
    const sent: unknown[] = [];
    await tab.route('**/board/goals/rules/models', route => {
      sent.push(route.request().postDataJSON());
      return sent.length === 2 ? route.fulfill({status: 409, json: {error: 'the machine’s settings were not changed'}}) : route.fulfill({json: {}});
    });
    await tab.evaluate(() => void (location.hash = 'rules'));
    await tab.getByRole('button', {name: 'Change', exact: true}).click();
    const window = tab.getByRole('dialog', {name: 'Models'});
    for (const role of ['Goal lead', 'Reviewer']) {
      await window.getByRole('combobox', {name: role}).click();
      await tab.getByRole('option', {name: 'Opus'}).click();
    }
    await window.getByRole('button', {name: 'Save'}).click();
    await window.getByText('Saved: Goal lead. Not saved: Reviewer.').waitFor();
    assert.deepEqual(sent, [{project: names[0], roles: {'goal-lead': 'strong'}}, {project: names[1], roles: {reader: 'strong'}}]);
  }, /409/);
});

test('the menu has five rows in sight, the rest folded, and a number on the Inbox alone', () => {
  // The dot of Findings is for what only the person can fix.
  board = {...withGoals(), findings: [{kind: 'bug', subject: 'agent-fleet', detail: 'an impossible state'}]};
  return open('#tab=goals&token=good', COMPUTER, async tab => {
    const menu = tab.getByRole('navigation').first();
    await menu.getByRole('link', {name: /^Rules/}).waitFor();
    for (const name of [/^Inbox/, /^Goals/, /^Panes/, /^Agents/]) await menu.getByRole('link', {name}).waitFor();
    for (const name of [/^Kanban/, /^Findings/]) assert.equal(await menu.getByRole('link', {name}).isVisible(), false);
    assert.deepEqual((await menu.getByRole('link').allTextContents()).filter(text => /\d/.test(text)).map(text => text.replace(/\d+/, '')), ['Inbox']);
    // Folded, the group says that something in it needs a look; opened, the tab under it does.
    const health = menu.getByRole('button', {name: /^Health/});
    await health.getByRole('img', {name: 'something needs a look'}).waitFor();
    await health.click();
    await menu.getByRole('link', {name: /^Findings/}).getByRole('img', {name: 'something needs a look'}).waitFor();
    await menu.getByRole('link', {name: /^Findings/}).click();
    await health.click();
    // The tab one stands on stays in sight.
    assert.equal(await menu.getByRole('link', {name: /^Findings/}).isVisible(), true);
  });
});

test('a finding the fleet handles itself puts no dot in the menu', () => {
  board = {...withGoals(), findings: [{kind: 'stale', subject: agent('cart'), detail: 'nothing new for 2 hours'}]};
  return open('#tab=findings&token=good', COMPUTER, async tab => {
    const menu = tab.getByRole('navigation').first();
    await menu.getByRole('link', {name: /^Findings/}).waitFor();
    assert.equal(await menu.getByRole('link', {name: /^Findings/}).getByRole('img', {name: 'something needs a look'}).count(), 0);
  });
});

for (const [label, mode] of [['Allow it', 'leads'], ['Keep mine', 'visible']] as const) {
  test(`“${label}” writes ${mode}, says a refusal as other presses do, and the box goes`, () => {
    const rows = [{decision: 'What a user sees', who: 'You', source: 'Default'}];
    rules = {project: 'storefront', mode: {word: 'visible', from: 'yours'}, asked: 'leads', rows, writes: true};
    return open('#tab=goals&token=good', COMPUTER, async tab => {
      const posted: unknown[] = [];
      await tab.route('**/board/goals/rules', route => {
        posted.push(route.request().postDataJSON());
        if (posted.length === 1) return route.fulfill({status: 409, json: {error: 'merges of o/shop run on box'}});
        rules = {project: 'storefront', mode: {word: mode, from: 'yours'}, rows, writes: true};
        return route.fulfill({json: {}});
      });
      await tab.evaluate(() => void (location.hash = 'rules/storefront'));
      await tab.getByRole('button', {name: label, exact: true}).click();
      await tab.getByText('Not saved: merges of o/shop run on box').waitFor();
      await tab.getByRole('button', {name: 'Try again'}).click();
      await tab.clock.runFor(4000);
      await tab.getByRole('button', {name: label, exact: true}).waitFor({state: 'detached'});
      assert.deepEqual(posted, [{project: 'storefront', mode}, {project: 'storefront', mode}]);
    }, /409/);
  });
}

test('“Save” sends the chosen mode and says a refusal as other presses do', () => {
  const rows = [{decision: 'What a user sees', who: 'You', source: 'Default'}];
  rules = {project: 'storefront', mode: {word: 'ask', from: 'yours'}, rows, writes: true};
  return open('#tab=goals&token=good', COMPUTER, async tab => {
    const posted: unknown[] = [];
    await tab.route('**/board/goals/rules/save', route => {
      posted.push(route.request().postDataJSON());
      if (posted.length === 1) return route.fulfill({status: 409, json: {error: 'update agent-fleet on box first'}});
      return route.fulfill({json: {}});
    });
    await tab.evaluate(() => void (location.hash = 'rules/storefront'));
    await tab.getByRole('radio', {name: /^The fleet does not merge/}).click();
    const save = tab.getByRole('button', {name: 'Save', exact: true});
    await save.click();
    await tab.getByText('Not saved: update agent-fleet on box first').waitFor();
    await tab.getByRole('button', {name: 'Try again'}).click();
    await tab.getByText(/^Not saved:/).waitFor({state: 'detached'});
    assert.equal(await save.isDisabled(), true);
    const sent = {project: 'storefront', mode: 'never'};
    assert.deepEqual(posted, [sent, sent]);
  }, /409/);
});

for (const options of WIDTHS) {
  const {width} = options.viewport;
  test(`“This was mine to decide”, at ${width} px: asks what it should be, and says who was told`, () => {
    const d = {words: 'In three pull requests', by: agent('shop-lead'), at: new Date().toISOString()};
    const before = {...goalPage(), writes: true};
    const taken = {claimedAt: new Date().toISOString(), told: [agent('shop-lead'), agent('storefront-lead')]};
    page = {...before, decided: [{...d, id: 'd1', claimable: true}, {...d, id: 'd2', claimable: true}, {...d, id: 'd3', claimedAt: new Date().toISOString()}]};
    return open('#tab=goals&token=good', options, async tab => {
      const posted: {do?: string; ask?: string; words?: string}[] = [];
      await tab.route('**/board/goals', route => {
        const body = route.request().postDataJSON();
        posted.push(body);
        if (posted.length === 1) return route.fulfill({status: 409, json: {error: 'say it shorter and press Send'}});
        const first = {...d, id: 'd1', ...taken, claimedWords: 'Two, please'};
        page = {...before, decided: [first, body.ask === 'd2' ? {...d, id: 'd2', ...taken, told: ['coordinator']} : {...d, id: 'd2', claimable: true}]};
        return route.fulfill({json: {}});
      });
      await tab.getByRole('link', {name: new RegExp(WORDS)}).click();
      await tab.getByText(/(What the agents wrote to each other|Between the agents): 3 messages/).click();
      // A claim from before who was told was kept.
      await tab.getByText(/You said this was yours, .+\. Passed on\./).waitFor();
      const press = tab.getByRole('button', {name: 'This was mine to decide'});
      await press.first().click();
      const field = tab.getByRole('textbox', {name: 'What should it be?'});
      // The claim's own: the talk with the lead has a Send too.
      const send = tab.getByRole('button', {name: 'Leave it, but ask me next time'}).locator('..').getByRole('button', {name: 'Send', exact: true});
      assert.equal(await send.isDisabled(), true);
      await field.fill(' Two, please ');
      await fits(tab);
      await send.click();
      await tab.getByText('Not saved: say it shorter and press Send').waitFor();
      assert.equal(await field.inputValue(), ' Two, please ');
      await field.fill('Three, please');
      await tab.getByRole('button', {name: 'Try again'}).click();
      await tab.clock.runFor(4000);
      await tab.getByText('Told shop-lead and storefront-lead. The old decision holds until the lead changes it. Change the rule', {exact: false}).waitFor();
      await tab.getByRole('link', {name: 'Change the rule'}).first().waitFor();
      assert.equal(await tab.getByRole('link', {name: 'Change the rule'}).first().getAttribute('href'), '#rules/storefront');
      await tab.getByText('The old decision holds until the lead changes it.', {exact: false}).waitFor();
      await press.click();
      await tab.getByRole('button', {name: 'Leave it, but ask me next time'}).click();
      await tab.clock.runFor(4000);
      await tab.getByText('You left it as it is. Told the coordinator just now.', {exact: false}).waitFor();
      const sent = {do: 'claim', ask: 'd1', words: 'Two, please'};
      assert.deepEqual(posted.map(({do: what, ask, words}) => ({do: what, ask, ...(words && {words})})), [sent, {...sent, words: 'Three, please'}, {do: 'claim', ask: 'd2'}]);
      await fits(tab);
    }, /409/);
  });
}

for (const options of WIDTHS) {
  const {width} = options.viewport;
  test(`what became of a Save is said where it was pressed, at ${width} px`, () => {
    const pr = (number: number, value: string, more: object = {}) => ({number, url: `https://example.com/o/storefront/pull/${number}`, value, is: 'open', ...more});
    const row = {decision: 'Deploy, rollout', key: 'deploy', who: 'You', source: 'Repository, waits for your yes', noPull: true};
    const other = {decision: 'What a user sees', key: 'user_sees', who: 'You', source: 'Default'};
    rules = {project: 'storefront', mode: {word: 'ask', from: 'yours'}, rows: [row, other], projectLead: {agent: agent('shop-lead')}, writes: true};
    return open('#tab=goals&token=good', options, async tab => {
      await tab.evaluate(() => void (location.hash = 'rules/storefront'));
      await tab.getByText('from the repository, waits for your yes').waitFor();
      assert.equal(await tab.getByText(/pull request #/i).count(), 0);
      // The one Save is under the choice it writes, and off until the choice differs from what holds.
      const save = tab.getByRole('button', {name: 'Save', exact: true});
      const y = async (at: {boundingBox(): Promise<{y: number} | null>}) => (await at.boundingBox())!.y;
      assert.ok((await y(save)) > (await y(tab.getByRole('radio', {name: /^The fleet does not merge/}))));
      assert.ok((await y(save)) < (await y(tab.getByRole('heading', {name: 'Who decides what'}))));
      assert.equal(await save.isDisabled(), true);
      await tab.getByRole('radio', {name: /^Leads decide/}).click();
      assert.equal(await save.isDisabled(), false);
      await tab.getByRole('radio', {name: /^Ask me every time/}).click();
      assert.equal(await save.isDisabled(), true);

      const says = async (mode: object | undefined, seen: object, words: string[]) => {
        rules = {project: 'storefront', mode: {word: 'ask', from: 'yours'}, waits: mode, rows: [row, {...other, waits: seen}], writes: true};
        await tab.clock.runFor(11_000);
        for (const text of words) await tab.getByText(text).first().waitFor();
        await fits(tab);
      };
      await says(pr(8, 'leads'), pr(9, 'lead'), [
        'Saved. The new rule holds once pull request #8(opens in new tab) merges. Nothing for you to do.',
        'Saved. The goal lead decides once pull request #9(opens in new tab) merges. Nothing for you to do.',
      ]);
      const [mode, seen] = [8, 9].map(n => tab.getByRole('link', {name: new RegExp(`^pull request #${n}`)}));
      assert.equal(await seen.getAttribute('href'), pr(9, 'lead').url);
      assert.ok((await y(mode)) > (await y(save)) && (await y(mode)) < (await y(tab.getByRole('heading', {name: 'Who decides what'}))));
      assert.ok((await y(seen)) > (await y(tab.getByText('What a user sees', {exact: true}))));
      await says(pr(8, 'never', {holds: true, mine: true}), pr(9, 'you', {mine: true}), [
        'Saved. It holds now; pull request #8(opens in new tab) puts it in the repository once you merge it.',
        'Saved. Merge pull request #9(opens in new tab), then you decide again.',
      ]);
      await says(pr(8, 'leads', {is: 'closed'}), pr(9, 'lead', {is: 'moved'}), [
        'Pull request #8(opens in new tab) was closed. Nothing changed; choose it and press Save again.',
        'Pull request #9(opens in new tab) changed after your yes. It waits for your yes again: press Change to save again.',
      ]);
      await says(undefined, pr(9, 'lead', {is: 'merged'}), ['Pull request #9(opens in new tab) is merged. It holds in a minute.']);
      // Moved where the person merges it themselves: no yes is waited for.
      await says(pr(8, 'never', {is: 'moved', holds: true, mine: true}), pr(9, 'lead', {is: 'moved', mine: true}), [
        'Pull request #8(opens in new tab) changed after your yes. Look at it before you merge it.',
        'Pull request #9(opens in new tab) changed after your yes. Look at it before you merge it.',
      ]);
      // A stricter mode that holds already, moved: Save takes it again.
      await tab.getByRole('radio', {name: /^Ask me every time/}).click();
      // A pull request waits for another: the choice that holds asks the hub how to take it back.
      assert.equal(await save.isDisabled(), false);
      const posted: unknown[] = [];
      await tab.route('**/board/goals/rules/save', route => (posted.push(route.request().postDataJSON()), route.fulfill({json: {}})));
      await says(pr(8, 'ask', {is: 'moved', holds: true}), {number: 9, url: 'https://example.com/9', value: 'lead', is: 'open'}, ['Pull request #8(opens in new tab) changed after your yes. It waits for your yes again: press Save again.']);
      assert.equal(await save.isDisabled(), false);
      await save.click();
      await tab.clock.runFor(1000);
      assert.deepEqual(posted, [{project: 'storefront', mode: 'ask'}]);
    });
  });
}

test('rules the hub cannot read say the hub’s reason', () => {
  rules = undefined;
  return open('#tab=goals&token=good', COMPUTER, async tab => {
    await tab.route('**/board/goals/rules?*', route => route.fulfill({status: 409, json: {error: 'fleet.toml: expected a table'}}));
    await tab.evaluate(() => void (location.hash = 'rules/storefront'));
    await tab.getByText('fleet.toml: expected a table. Asking again.', {exact: true}).waitFor();
  }, /409/);
});

test('a long group shows three, and the rest on a press', () => {
  const [first] = goalPage().tasks;
  page = {...goalPage(), tasks: Array.from({length: 40}, (_, i) => ({...first, id: `task:${i}`, kind: 'todo', title: `Measure step ${i + 1} of an order`}))};
  return open(`#tab=goals&token=good`, PHONE, async tab => {
    await tab.getByRole('link', {name: new RegExp(WORDS)}).click();
    await tab.getByText('37 more').waitFor();
    assert.equal(await tab.getByText('Measure step 4 of an order').count(), 0);
    await tab.getByText('37 more').click();
    await tab.getByText('Measure step 40 of an order').waitFor();
    await fits(tab);
  });
});

test('Back gives the row the focus; coming to Goals from another tab takes none', () =>
  open('#tab=goals&token=good', COMPUTER, async tab => {
    await tab.getByRole('link', {name: new RegExp(WORDS)}).click();
    await tab.getByRole('heading', {name: WORDS}).waitFor();
    await unfold(tab);
    await tab.getByRole('link', {name: /^Tree\b/}).click();
    await tab.getByRole('heading', {level: 1, name: 'Tree'}).waitFor();
    await tab.getByRole('link', {name: /^Goals\b/}).click();
    await tab.getByText('12 goals: 6 move, 4 wait for you, 2 stuck.').waitFor();
    assert.notEqual(await tab.evaluate(() => document.activeElement?.getAttribute('href')), `#goals/${CHECKOUT}`);
  }));

test('a goal the hub does not have says so', () =>
  open('#tab=goals&token=good', COMPUTER, async tab => {
    await tab.getByText('12 goals: 6 move, 4 wait for you, 2 stuck.').waitFor();
    await tab.evaluate(() => void (location.hash = 'goals/goal:not-there'));
    await tab.getByRole('heading', {name: 'There is no such goal'}).waitFor();
  }, /404/));

test('a hub older than goals: the tab stays and says to update it', async () => {
  board = BOARD;
  for (const size of WIDTHS)
    await open('#tab=goals&token=good', size, async tab => {
      await tab.getByRole('heading', {name: 'This hub is older than goals'}).waitFor();
      await tab.getByText('Update it to see them.', {exact: true}).waitFor();
      await tab.getByRole('link', {name: /^Goals\b/}).waitFor();
      await fits(tab);
    });
});

const NO_GOALS = {...withGoals().goals!, rows: [], projects: [], byLead: [], counts: {goals: 0, waits: 0, still: 0, nobody: 0}, inbox: 0, waiting: [], fresh: [], noted: []};

for (const size of WIDTHS) {
  const width = size.viewport.width;
  test(`an empty fleet at ${width} px: the tab is there with no badge, says what a goal is for and offers Start new`, () => {
    board = {...BOARD, inbox: [], given: {coordinator: agent('coordinator'), sent: []}, goals: NO_GOALS};
    return open('#tab=goals&token=good', size, async tab => {
      await tab.getByRole('heading', {name: 'No goals yet'}).waitFor();
      await tab.getByText('A goal is a result you want. Say it once: the fleet splits it into tasks and works until it is reached.', {exact: true}).waitFor();
      // One button, in the middle: none in the corner.
      assert.equal(await tab.getByRole('button', {name: 'Start new'}).count(), 1);
      await tab.getByRole('button', {name: 'Start new'}).click();
      await tab.getByRole('dialog').waitFor();
      assert.equal(await tab.getByRole('link', {name: /^Goals\s*0/}).count(), 0);
    });
  });

  test(`goals that all ended at ${width} px: they show, with Start new above`, () => {
    board = {...BOARD, given: {coordinator: agent('coordinator'), sent: []}, goals: {...NO_GOALS, projects: [{name: 'shop', decisions: {open: 0}, noGoal: {open: 0, working: 0}, reached: 0, dropped: 1}]}};
    return open('#tab=goals&token=good', size, async tab => {
      await tab.getByText('1 goal dropped').waitFor();
      await tab.getByRole('button', {name: 'Start new'}).first().waitFor();
      assert.equal(await tab.getByRole('heading', {name: 'No goals yet'}).count(), 0);
      await fits(tab);
    });
  });
}

test('the Goals file is asked for when a goal can be shown, and a failure says so and is tried again', async () => {
  board = BOARD;
  await open('#tab=inbox&token=good', COMPUTER, async tab => {
    await tab.getByText('Live', {exact: false}).first().waitFor();
    assert.equal(await tab.evaluate(() => performance.getEntriesByName(new URL('/board/app/test/tabs.js', location.href).href).length), 0);
  });
  board = withGoals();
  let isDown = true;
  await open('#tab=inbox&token=good', COMPUTER, async tab => {
    await tab.route('**/board/app/*/tabs.js', route => (isDown ? route.fulfill({status: 500}) : route.fallback()));
    await tab.getByRole('link', {name: /^Goals\b/}).click();
    await tab.getByText('Goals did not load. Trying again.').waitFor();
    isDown = false;
    await tab.clock.runFor(4000);
    await tab.getByText('12 goals: 6 move, 4 wait for you, 2 stuck.').waitFor();
  }, /500/);
});

test('after an update an open page says so, offers Reload and keeps what was typed', async () => {
  board = {...withGoals(), given: {coordinator: agent('coordinator'), sent: []}};
  await open('#tab=inbox&token=good', COMPUTER, async tab => {
    // The hub has another build now: the other tabs are not found, nor is this page's own script.
    await tab.route('**/board/app/*/tabs.js', route => route.fulfill({status: 404}));
    await tab.route('**/board/app/*/main.js', route => (route.request().method() === 'HEAD' ? route.fulfill({status: 404}) : route.fallback()));
    await tab.reload();
    let loads = 0;
    tab.on('load', () => loads++);
    await tab.getByRole('button', {name: /^Start new/}).first().click();
    await tab.locator('textarea').first().fill('half a sentence');
    await tab.evaluate(() => void (location.hash = 'goals'));
    await tab.getByText('The hub serves a newer or older page. Reload to see Goals.').waitFor();
    await tab.clock.runFor(10_000);
    assert.equal(loads, 0);
    await tab.getByRole('button', {name: 'Reload'}).waitFor();
    // The window closed with the tab: opened again on the Inbox, it has the words.
    await tab.evaluate(() => void (location.hash = 'inbox'));
    await tab.getByRole('button', {name: /^Start new/}).first().click();
    assert.equal(await tab.locator('textarea').first().inputValue(), 'half a sentence');
  }, /status of 404/);
});

// What the hub sends when every goal has ended, and for unlooked tasks under a goal with no lead.
test('leads with no goal and no open goal: By project keeps the reached ones, By lead the lead', () => {
  board = {...board, goals: {...withGoals().goals!, rows: [], projects: [{name: 'shop', decisions: {open: 0}, noGoal: {open: 0, working: 0}, reached: 1}], byLead: [{lead: {agent: agent('stock-lead')}, goals: [], noGoalSince: new Date().toISOString()}]}};
  return open('#tab=goals&token=good', COMPUTER, async tab => {
    await tab.getByText('1 goal reached').waitFor();
    await tab.getByRole('radio', {name: 'By lead'}).click();
    await tab.getByText('stock-lead').waitFor();
  });
});

test('a goal with no lead is not said to be unconfirmed', () => {
  page = {...goalPage(), lead: undefined, behind: {notLooked: 2}, said: undefined};
  return open(`#goals/${CHECKOUT}`, {...COMPUTER, storageState: {cookies: [], origins: []}}, async tab => {
    await tab.getByLabel('Token').fill('good');
    await tab.keyboard.press('Enter');
    await tab.getByText('Nobody answers for this goal yet').waitFor();
    assert.equal(await tab.getByText('Has not confirmed', {exact: false}).count(), 0);
  });
});

// #3306.
const CLOSED = {by: 'agent:studio/shop/coordinator', words: 'Close the checkout goal, it is done.\nOpen no new one for the rest.'};
const PICTURES = process.env.PICTURES;
for (const options of WIDTHS) {
  const {width} = options.viewport;
  const said = 'Closed by the coordinator on your words: “Close the checkout goal';
  test(`at ${width} px: an ended goal says who closed it and on which words, with Reopen`, () => {
    page = {...goalPage(), phase: 'reached', ended: CLOSED};
    return open(`#goals/${CHECKOUT}`, {...options, colorScheme: 'dark', storageState: {cookies: [], origins: []}}, async tab => {
      await tab.getByLabel('Token').fill('good');
      await tab.keyboard.press('Enter');
      await tab.getByText(said, {exact: false}).waitFor();
      await tab.getByRole('button', {name: 'Reopen'}).waitFor();
      await fits(tab);
      if (PICTURES) await tab.screenshot({path: `${PICTURES}/goal-${width}.png`});
    });
  });
  test(`at ${width} px: the ended goals of a project say it too, each with Reopen`, () => {
    board = {...board, goals: {...withGoals().goals!, rows: [], byLead: [], projects: [{name: 'shop', decisions: {open: 0}, noGoal: {open: 0, working: 0}, reached: 1}]}};
    ended = {goals: [{id: CHECKOUT, text: 'A buyer pays in one step', outcome: 'reached', at: new Date().toISOString(), ended: CLOSED}]};
    return open('#tab=goals&token=good', {...options, colorScheme: 'dark'}, async tab => {
      await tab.getByText('1 goal reached').click();
      await tab.getByText(said, {exact: false}).waitFor();
      await tab.getByRole('button', {name: 'Reopen'}).waitFor();
      await fits(tab);
      if (PICTURES) await tab.screenshot({path: `${PICTURES}/list-${width}.png`});
    });
  });
}

for (const phase of ['reached', 'dropped'] as const) {
  test(`a ${phase} goal with no task says nobody is making one (#2166)`, () => {
    page = {...goalPage(), phase, lead: undefined, tasks: []};
    return open(`#goals/${CHECKOUT}`, {...COMPUTER, storageState: {cookies: [], origins: []}}, async tab => {
      await tab.getByLabel('Token').fill('good');
      await tab.keyboard.press('Enter');
      await tab.getByText('No task', {exact: true}).waitFor();
      assert.equal(await tab.getByText(/choosing a lead|makes the tasks|No task yet/).count(), 0);
    });
  });
}

for (const options of WIDTHS) {
  const {width} = options.viewport;
  test(`at ${width} px: a lead gone with no date, and a proposed goal that also asks`, () => {
    const goals = withGoals().goals!;
    const change = (r: (typeof goals.rows)[number]) =>
      r.id === 'goal:no-downtime' ? {...r, lead: {agent: r.lead!.agent, gone: true as const}} : r.id === 'goal:gift-to-another' ? {...r, waits: {n: 1, ask: 'accept' as const}} : r;
    board = {...board, goals: {...goals, rows: goals.rows.map(change), byLead: goals.byLead.map(g => (g.lead?.gone ? {...g, lead: {agent: g.lead.agent, gone: true as const}} : g))}};
    page = {...goalPage(), lead: {agent: agent('release-lead'), gone: true}};
    return open('#tab=goals&token=good', options, async tab => {
      await tab.getByText('Gone', {exact: true}).first().waitFor();
      assert.equal(await tab.getByText('Gone for', {exact: false}).count(), 0);
      await tab.getByText('Start it?', {exact: false}).first().waitFor();
      const asking = tab.locator('tr, li').filter({hasText: 'A gift can be sent'}).first();
      assert.match((await asking.textContent())!, /1 waits for you · Start it\?/);
      await tab.getByRole('link', {name: new RegExp(WORDS)}).click();
      await tab.getByText('Gone: nobody answers for this goal').waitFor();
      await fits(tab);
    });
  });
}


/** The board of a hub that shows what is new, with one project led. */
function mapped(): Board {
  const b = withGoals();
  b.goals!.writes = true;
  b.goals!.projects[0].lead = {agent: agent('storefront-lead')};
  b.goals!.projects[0].rules = true;
  return b;
}
const cutOrOver = (tab: Page) =>
  tab.locator('[data-map]').evaluate(map => {
    const boxes = [...map.querySelectorAll('a, button')].map(a => a.getBoundingClientRect());
    return boxes.flatMap((x, i) => boxes.slice(i + 1).filter(y => x.left < y.right - 1 && y.left < x.right - 1 && x.top < y.bottom - 1 && y.top < x.bottom - 1)).length;
  });

test('no map from a hub that shows nothing new: its address shows the projects', () =>
  open('#tab=goals&token=good', COMPUTER, async tab => {
    await tab.evaluate(() => void (location.hash = 'goals/map'));
    await tab.getByRole('radio', {name: 'By project', checked: true}).waitFor();
    assert.equal(await tab.getByRole('radio', {name: 'Map'}).count(), 0);
    assert.equal(await tab.locator('[data-map]').count(), 0);
  }));

for (const options of WIDTHS) {
  const {width} = options.viewport;
  test(`the map at ${width} px: goals, their leads and who leads each project`, () => {
    board = mapped();
    return open('#tab=goals&token=good', options, async tab => {
      await widen(tab);
      await tab.getByRole('radio', {name: 'Map'}).click();
      const map = tab.locator('[data-map]');
      await map.getByRole('button', {name: /^storefront-lead/}).waitFor();
      assert.match(tab.url(), /#goals\/map$/);
      await map.getByRole('button', {name: /^storefront ?, led by storefront-lead/}).waitFor();
      await map.getByRole('link', {name: /Returns work.*/}).getByText('Nobody yet').waitFor();
      assert.equal(await cutOrOver(tab), 0);
      await fits(tab);
      if (width === 390) {
        assert.deepEqual(await small(tab), []);
        // A new goal's question and its tag each have their line: neither is cut.
        const gift = map.locator('a', {hasText: 'A gift can be sent'});
        const box = (await gift.boundingBox())!;
        const tag = await gift.getByText('Nobody yet').boundingBox();
        assert.ok(tag!.x + tag!.width <= box.x + box.width, 'the tag is cut at the side');
        assert.ok(tag!.y > (await gift.getByText('Start it?').boundingBox())!.y, 'the tag stands below');
        assert.equal(await gift.getByText('Nobody yet').evaluate(n => n.scrollWidth > n.clientWidth), false);
        // One project at a time, the others one press away.
        assert.equal(await map.getByRole('link', {name: /^The app is in both/}).count(), 0);
        await tab.getByRole('button', {name: /^shop-app · 1 waits · nobody leads$/}).click();
        await map.getByRole('link', {name: /The app is in both/}).waitFor();
        await map.getByText('Nobody leads it').waitFor();
        // Grey, as "Nobody" of Rules: no tag.
        assert.equal(await map.getByText('Nobody leads it').evaluate(n => {
          const grey = n.ownerDocument.body.appendChild(n.ownerDocument.createElement('span'));
          grey.style.color = 'var(--color-text-secondary)';
          const is = getComputedStyle(n).color === getComputedStyle(grey).color;
          grey.remove();
          return is;
        }), true);
        // A lead pressed with no goal here: the filter says so, with its way back.
        await tab.getByRole('button', {name: /^storefront · /}).click();
        await map.getByRole('button', {name: /^storefront-lead/}).click();
        await tab.getByRole('button', {name: /^Clear/}).click();
        await map.getByRole('link', {name: /Returns work.*/}).waitFor();
      } else {
        for (const {id} of board.goals!.rows) await map.locator(`a[href="#goals/${id}"]`).waitFor();
        // A project pressed stays on the map alone; its rules are a link beside its name.
        assert.equal(await map.getByRole('link', {name: 'Rules', exact: true}).first().getAttribute('href'), '#rules/storefront');
        // Only where the hub says the Rules screen answers.
        assert.equal(await map.getByRole('link', {name: 'Rules', exact: true}).count(), 1);
        await map.getByRole('button', {name: /^search\b(?!-)/}).click();
        assert.equal(await tab.getByRole('textbox', {name: 'Filter'}).inputValue(), 'search');
        await tab.getByRole('textbox', {name: 'Filter'}).fill('');
        await map.getByRole('button', {name: /^stock-lead/}).getByText('No goal').waitFor();
        // A lead pressed: what it has to do with, alone.
        await map.getByRole('button', {name: /^search-lead/}).click();
        await map.getByRole('link', {name: /typing mistake/}).waitFor();
        assert.equal(await map.getByRole('link', {name: /^The app is in both/}).count(), 0);
        // One that leads a project and has no goal keeps the project, with its dashed line.
        await tab.getByRole('textbox', {name: 'Filter'}).fill('');
        await map.getByRole('button', {name: /^storefront-lead/}).click();
        await map.getByRole('button', {name: /^storefront ?, led by storefront-lead/}).waitFor();
        await map.getByRole('link', {name: /typing mistake/}).waitFor({state: 'detached'});
        assert.equal(await map.locator('path[stroke-dasharray]').count(), 1);
        // And one with no goal at all stays itself.
        await tab.getByRole('textbox', {name: 'Filter'}).fill('');
        await map.getByRole('button', {name: /^stock-lead/}).click();
        await map.getByRole('button', {name: /^storefront ?, led by/}).waitFor({state: 'detached'});
        await map.getByRole('button', {name: /^stock-lead/}).getByText('No goal').waitFor();
      }
    });
  });
}

/** The bodies of the presses the page sends from here on. */
async function presses(tab: Page) {
  const sent: Record<string, unknown>[] = [];
  await tab.route('**/board/goals', route => {
    const {press, ...body} = route.request().postDataJSON() as Record<string, unknown>;
    sent.push(body);
    return route.fulfill({json: {now: new Date().toISOString()}});
  });
  return sent;
}

/** The hub's answers to the presses on proposals: `a` has a lead by the time it is dropped, `f`
 *  has work under it, and `b` was started from another screen. */
const REFUSED: Record<string, string> = {a: 'search-lead has the goal already: open it to give it up', f: 'work is under the goal already: open it to give it up'};
async function decides(tab: Page) {
  const sent: Record<string, unknown>[] = [];
  await tab.route('**/board/goals', route => {
    const {press, ...body} = route.request().postDataJSON() as Record<string, unknown>;
    sent.push(body);
    const refused = body.do === 'unstart' && REFUSED[body.proposal as string];
    if (refused) return route.fulfill({status: 409, json: {error: refused}});
    const isAlready = body.do === 'proposal' && body.accept && body.proposal === 'b';
    return route.fulfill({json: {now: new Date().toISOString(), goal: 'goal:cache', text: isAlready ? 'Words of another screen.' : body.text, told: [agent('release-lead')], already: isAlready || undefined}});
  });
  return sent;
}

for (const options of WIDTHS) {
  const {width} = options.viewport;
  test(`who leads a project, at ${width} px: the card, its window, and the press`, () => {
    board = withGoals();
    board.goals!.leads = [agent('checkout-lead'), agent('search-lead')];
    rules = {project: 'storefront', rows: [], writes: true};
    return open('#tab=goals&token=good', options, async tab => {
      const sent = await presses(tab);
      await tab.evaluate(() => void (location.hash = 'rules/storefront'));
      await tab.getByText('Questions go to the coordinator.').waitFor();
      await tab.getByRole('button', {name: 'Name a lead'}).click();
      const window = tab.getByRole('dialog', {name: 'Who leads storefront'});
      await window.getByRole('radio', {name: 'Nobody', checked: true}).waitFor();
      await window.getByRole('radio', {name: 'search-lead'}).click();
      await window.getByRole('button', {name: 'Save'}).click();
      await window.waitFor({state: 'detached'});
      assert.deepEqual(sent, [{do: 'lead', project: 'storefront', lead: agent('search-lead')}]);
      await fits(tab);
    });
  });

  test(`a row your settings keep, at ${width} px: said on opening, and Save only with the tick`, () => {
    board = withGoals();
    const row = {decision: 'Deploy, rollout', key: 'deploy', who: 'You', source: 'Your settings', elsewhere: 'You', noPull: true};
    rules = {project: 'storefront', rows: [row], writes: true};
    return open('#tab=goals&token=good', options, async tab => {
      const sent: unknown[] = [];
      await tab.route('**/board/goals/rules/save', route => {
        sent.push(route.request().postDataJSON());
        return route.fulfill({json: {}});
      });
      await tab.evaluate(() => void (location.hash = 'rules/storefront'));
      await tab.getByRole('button', {name: 'Change', exact: true}).click();
      const window = tab.getByRole('dialog', {name: 'Deploy, rollout'});
      await window.getByText('Your settings on the fleet’s computer keep this one yours.').waitFor();
      const tick = window.getByRole('checkbox', {name: 'Stop keeping it yours, for all projects on the fleet’s computer'});
      // With "You" chosen there is nothing to tick.
      assert.equal(await tick.count(), 0);
      await window.getByRole('radio', {name: /^Goal lead/}).check();
      await window.getByText('Other projects still ask you, unless you gave it away there too.').waitFor();
      assert.equal(await tick.isChecked(), false);
      assert.equal(await window.getByRole('button', {name: 'Save'}).isDisabled(), true);
      // The repository says "lead" already: no pull request is promised.
      await window.getByText('No pull request: storefront says so already. Saving is your yes to it.').waitFor();
      await tick.check();
      await window.getByRole('button', {name: 'Save'}).click();
      await window.waitFor({state: 'detached'});
      assert.deepEqual(sent, [{project: 'storefront', key: 'deploy', who: 'lead', unkeep: true}]);
      await fits(tab);
    });
  });

  test(`the order of projects, at ${width} px: moved in its window, saved as it stands there`, () => {
    board = withGoals();
    board.goals!.writes = true;
    board.goals!.order = ['storefront', 'search', 'shop-app'];
    return open('#tab=goals&token=good', options, async tab => {
      const sent = await presses(tab);
      await tab.getByRole('button', {name: 'Order of projects'}).click();
      const window = tab.getByRole('dialog', {name: 'Order of projects'});
      await window.getByText('What waits for a turn goes by this order. Running work is not stopped.').waitFor();
      assert.equal(await window.getByRole('button', {name: 'Move storefront up'}).isDisabled(), true);
      await window.getByRole('button', {name: 'Move search up'}).click();
      await window.getByRole('button', {name: 'Save'}).click();
      await window.waitFor({state: 'detached'});
      assert.deepEqual(sent, [{do: 'order', projects: ['search', 'storefront', 'shop-app']}]);
      await fits(tab);
    });
  });
}

for (const options of WIDTHS) {
  const {width} = options.viewport;
  test(`proposals at ${width} px: the line under a project, its page, a start, a drop and a no`, () => {
    board = withGoals();
    board.goals!.writes = true;
    board.goals!.projects[1].proposals = 2;
    const at = new Date(Date.now() - 2 * 3600e3).toISOString();
    const one = {by: agent('release-lead'), at, gain: 'A change is ready sooner', cost: 'One day'};
    proposals = {project: 'search', writes: true, proposals: [
      {name: 'a', text: 'Cache the pages at the edge', state: 'made', ...one},
      {name: 'b', text: 'Run the slow tests only on what changed', state: 'made', ...one},
      {name: 'f', text: 'Send one mail a day', state: 'made', ...one},
      {name: 'g', text: 'Keep a week of logs', state: 'made', ...one},
      {name: 'i', text: 'Draw the map anew', state: 'made', ...one},
      {name: 'h', text: 'Name the servers', state: 'accepted', ...one},
      {name: 'c', text: 'One shared list of tax rates', state: 'accepted', goal: CHECKOUT, ...one},
      {name: 'd', text: 'Build the app once', state: 'ended', says: 'A release takes 12 minutes', ...one},
      {name: 'e', text: 'Move search away', state: 'declined', says: 'Costs more than it saves', ...one},
    ]};
    return open('#tab=goals&token=good', options, async tab => {
      const sent = await decides(tab);
      await tab.getByRole('link', {name: '2 proposals wait for a decision'}).click();
      await tab.getByRole('heading', {name: 'Proposals of search'}).waitFor();
      for (const words of ['Waits for a decision 5', 'Decided 4', 'Started', 'Accepted', 'Done', 'Not started', 'A release takes 12 minutes', 'Costs more than it saves']) await tab.getByText(words, {exact: true}).first().waitFor();
      assert.equal(await tab.getByText('No outcome yet').count(), 0);
      assert.equal(await tab.getByRole('link', {name: 'One shared list of tax rates'}).getAttribute('href'), `#goals/${CHECKOUT}`);
      assert.equal(await tab.getByRole('link', {name: 'search', exact: true}).first().getAttribute('href'), '#goals/of/search');
      await fits(tab);
      const card = (words: string) => tab.getByRole('heading', {name: words}).locator('xpath=..');
      const window = tab.getByRole('dialog', {name: 'Start it as a goal'});
      const start = async (words: string, typed?: string) => {
        await card(words).getByRole('button', {name: 'Start it as a goal'}).click();
        if (typed) await window.getByRole('textbox', {name: 'What should be true in the end'}).fill(typed);
        await window.getByRole('button', {name: 'Start', exact: true}).click();
        await window.waitFor({state: 'detached'});
      };
      await card('Cache the pages at the edge').getByRole('button', {name: 'Start it as a goal'}).click();
      assert.equal(await window.getByRole('textbox', {name: 'What should be true in the end'}).inputValue(), 'Cache the pages at the edge');
      await window.getByRole('button', {name: 'Cancel'}).click();
      await window.waitFor({state: 'detached'});
      await start('Cache the pages at the edge', 'Pages open at once.');
      // The goal's words, not the proposal's.
      assert.equal(await tab.getByRole('link', {name: 'Pages open at once.'}).getAttribute('href'), '#goals/goal:cache');
      // A lead took it meanwhile: the card says that in place of the button.
      await card('Pages open at once.').getByRole('button', {name: 'Drop the goal'}).click();
      await tab.getByText('Started. search-lead leads it now, so it cannot be dropped here.').waitFor();
      assert.equal(await card('Pages open at once.').getByRole('button').count(), 0);
      assert.equal(await tab.getByText(/has the goal already/).count(), 0);
      await start('Send one mail a day');
      await card('Send one mail a day').getByRole('button', {name: 'Drop the goal'}).click();
      await tab.getByText('Started. Work is under it now, so it cannot be dropped here.').waitFor();
      await start('Keep a week of logs');
      await card('Keep a week of logs').getByRole('button', {name: 'Drop the goal'}).click();
      await tab.getByText('Dropped. The proposal is under Decided.').waitFor();
      assert.equal(await tab.getByRole('link', {name: 'Decided', exact: true}).getAttribute('href'), '#goals/proposals/search');
      await start('Run the slow tests only on what changed', 'Words that are lost.');
      await tab.getByText('Started already. The goal has its own words.').waitFor();
      assert.equal(await tab.getByRole('link', {name: 'Words of another screen.'}).getAttribute('href'), '#goals/goal:cache');
      assert.equal(await card('Words of another screen.').getByRole('button').count(), 0);
      await card('Draw the map anew').getByRole('button', {name: 'No', exact: true}).click();
      await tab.getByText('Not started. release-lead is told.').waitFor();
      assert.equal(await tab.getByRole('link', {name: 'Decided in search'}).getAttribute('href'), '#goals/proposals/search');
      await fits(tab);
      assert.deepEqual(sent.map(b => `${b.do} ${b.proposal} ${b.accept ?? ''}`.trim()), ['proposal a true', 'unstart a', 'proposal f true', 'unstart f', 'proposal g true', 'unstart g', 'proposal b true', 'proposal i false']);
      assert.equal(sent[0]!.text, 'Pages open at once.');
    }, /409/);
  });

  test(`what agents propose at ${width} px: at the end of the Inbox, the newest three and how many more`, () => {
    board = withGoals();
    board.goals!.writes = true;
    const at = new Date(Date.now() - 2 * 3600e3).toISOString();
    const of = (name: string, text: string) => ({name, text, project: 'search', by: agent('release-lead'), at, gain: 'A change is ready sooner', cost: 'One day'});
    board.goals!.suggested = {newest: [of('a', 'Cache the pages at the edge'), of('b', 'Run the slow tests only on what changed')], more: [{project: 'search', n: 4}]};
    return open('#tab=inbox&token=good', options, async tab => {
      const sent = await decides(tab);
      await tab.getByRole('heading', {name: 'Proposed by agents 6'}).waitFor();
      await tab.getByText('no hurry').waitFor();
      assert.equal(await tab.getByRole('link', {name: '4 more in search'}).getAttribute('href'), '#goals/proposals/search');
      await fits(tab);
      await tab.getByRole('button', {name: 'No', exact: true}).first().click();
      await tab.getByText('Not started. release-lead is told.').waitFor();
      // The hub lists it no more; the card says what became of it where it was pressed.
      board = {...board, goals: {...board.goals!, suggested: {newest: [of('b', 'Run the slow tests only on what changed')]}}};
      await tab.clock.fastForward(10_000);
      await tab.getByRole('heading', {name: 'Proposed by agents 1'}).waitFor();
      await tab.getByText('Not started. release-lead is told.').waitFor();
      assert.deepEqual(sent, [{do: 'proposal', proposal: 'a', accept: false}]);
    });
  });
}

test('a project named on a card opens the goals at its heading', () =>
  open('#tab=goals&token=good', {viewport: {width: 1200, height: 360}}, async tab => {
    await widen(tab);
    await tab.evaluate(() => void (location.hash = 'goals/of/search'));
    const heading = tab.getByRole('heading', {name: 'search', exact: true});
    await tab.waitForFunction(() => [...document.querySelectorAll('h2, h3, h4, h5, [role=heading]')].some(h => h.textContent === 'search' && h.getBoundingClientRect().top < 100));
    assert.ok((await heading.boundingBox())!.y < 100);
  }));

test('what a lead decided says who, by which rule and why on one line', () => {
  page = {...goalPage(), decided: [{id: 'l1', words: 'Read the shared tax table.', by: agent('checkout-lead'), at: new Date().toISOString(), rule: 'code design', why: 'One table is read already.'}]};
  return open('#tab=goals&token=good', COMPUTER, async tab => {
    await tab.getByRole('link', {name: new RegExp(WORDS)}).click();
    await tab.getByText('What the agents wrote to each other: 1 message', {exact: false}).click();
    await tab.getByText('checkout-lead, just now, by the rule “code design”: One table is read already.').waitFor();
    assert.equal(await tab.getByRole('link', {name: 'code design'}).getAttribute('href'), '#rules/storefront');
  });
});

for (const options of WIDTHS) {
  const {width} = options.viewport;
  test(`a row’s window at ${width} px: who decides, saved as a pull request, and no press on a built-in row`, () => {
    const rows = [
      {decision: 'Money, new keys and access', who: 'You', source: 'Built in'},
      {decision: 'Shared test server', key: 'test_server', who: 'Goal lead', source: 'Default'},
    ];
    rules = {project: 'storefront', rows, writes: true};
    return open('#tab=goals&token=good', options, async tab => {
      const sent: unknown[] = [];
      await tab.route('**/board/goals/rules/save', route => {
        sent.push(route.request().postDataJSON());
        return sent.length === 1 ? route.fulfill({status: 409, json: {error: 'the repository’s file on main says that already'}}) : route.fulfill({json: {}});
      });
      await tab.evaluate(() => void (location.hash = 'rules/storefront'));
      await tab.getByRole('button', {name: 'Change', exact: true}).first().waitFor();
      const change = tab.getByRole('button', {name: 'Change', exact: true});
      await change.click();
      assert.equal(await change.count(), 1);
      const window = tab.getByRole('dialog', {name: 'Shared test server'});
      for (const words of ['It comes to you as a question', 'The lead decides, and writes down why', 'Opens a pull request in storefront. Saving is your yes to it.']) await window.getByText(words).waitFor();
      // The word it has already: nothing is sent.
      await window.getByRole('button', {name: 'Save'}).click();
      await window.waitFor({state: 'detached'});
      await change.click();
      await window.getByRole('radio', {name: 'You'}).click();
      await window.getByRole('button', {name: 'Save'}).click();
      await window.getByText('Not saved: the repository’s file on main says that already').waitFor();
      await window.getByRole('button', {name: 'Save'}).click();
      await window.waitFor({state: 'detached'});
      assert.deepEqual(sent, [sent[0], {project: 'storefront', key: 'test_server', who: 'you'}]);
      await fits(tab);
    }, /409/);
  });
}

for (const options of WIDTHS) {
  const {width} = options.viewport;
  test(`the models window at ${width} px: a select for each role, and only what changed is saved`, () => {
    const models = [{role: 'Project lead', model: 'Opus', key: 'project-lead'}, {role: 'Goal lead', model: 'Sonnet', key: 'goal-lead'}, {role: 'Implementer', model: 'The lead picks'}];
    rules = {project: 'storefront', rows: [], models, choices: [{class: 'strong', model: 'Opus'}, {class: 'medium', model: 'Sonnet'}], writes: true};
    const first = board.goals!.projects[0].name;
    return open('#tab=goals&token=good', options, async tab => {
      const sent: unknown[] = [];
      await tab.route('**/board/goals/rules/models', route => {
        sent.push(route.request().postDataJSON());
        return sent.length === 1 ? route.fulfill({status: 409, json: {error: 'the machine’s settings were not changed'}}) : route.fulfill({json: {}});
      });
      await tab.evaluate(() => void (location.hash = 'rules'));
      await tab.getByRole('button', {name: 'Change', exact: true}).click();
      const window = tab.getByRole('dialog', {name: 'Models'});
      for (const words of ['Implementer: the lead picks by the task.', 'Set in: Your settings']) await window.getByText(words).waitFor();
      assert.equal(await tab.getByText(UNREAD).count(), 0);
      await window.getByRole('combobox', {name: 'Goal lead'}).click();
      await tab.getByRole('option', {name: 'Opus'}).click();
      await window.getByRole('button', {name: 'Save'}).click();
      await window.getByText('Not saved: the machine’s settings were not changed').waitFor();
      await window.getByRole('button', {name: 'Save'}).click();
      await window.waitFor({state: 'detached'});
      assert.deepEqual(sent[1], {project: first, roles: {'goal-lead': 'strong'}});
      await fits(tab);
    }, /409/);
  });
}

const orange = (tab: Page) => tab.evaluate(() => [...document.querySelectorAll<HTMLElement>('[role=main] [aria-hidden=true]')].filter(n => n.textContent === '● ').map(n => n.style.color));

test('a Save that waits for the person has an orange dot, on a merge and on a new yes', () => {
  const url = 'https://example.com/9';
  const rows = (waits: object) => [{decision: 'Deploy, rollout', key: 'deploy', who: 'You', source: 'Default', waits: {number: 9, url, value: 'lead', ...waits}}];
  rules = {project: 'storefront', rows: rows({is: 'open', mine: true}), models: [], writes: true};
  return open('#tab=goals&token=good', COMPUTER, async tab => {
    await tab.evaluate(() => void (location.hash = 'rules/storefront'));
    await tab.getByText('Saved. Merge pull request #9', {exact: false}).waitFor();
    assert.deepEqual(await orange(tab), ['var(--color-text-orange)']);
    rules = {project: 'storefront', rows: rows({is: 'moved'}), models: [], writes: true};
    await tab.clock.runFor(11_000);
    await tab.getByText('It waits for your yes again', {exact: false}).waitFor();
    assert.deepEqual(await orange(tab), ['var(--color-text-orange)']);
  });
});

test('the hub’s reasons a person cannot act on are said in their words', () => {
  rules = {project: 'storefront', rows: [{decision: 'Deploy, rollout', key: 'deploy', who: 'You', source: 'Default'}], models: [], writes: true};
  const reasons = ['update agent-fleet on box first: it runs another build than the hub', 'fleet.toml cannot be read: expected a table at line 3, column 1', 'this release does not write that yet', 'the repository’s file on main says that already', 'your settings file has a mistake'];
  return open('#tab=goals&token=good', COMPUTER, async tab => {
    let asked = 0;
    await tab.route('**/board/goals/rules/save', route => route.fulfill({status: 409, json: {error: reasons[asked++]}}));
    await tab.evaluate(() => void (location.hash = 'rules/storefront'));
    await tab.getByRole('button', {name: 'Change', exact: true}).click();
    const window = tab.getByRole('dialog', {name: 'Deploy, rollout'});
    await window.getByRole('radio', {name: /^Goal lead/}).check();
    const save = () => window.getByRole('button', {name: 'Save'}).click();
    await save();
    await window.getByText('Not saved: the computer “box” runs another version of agent-fleet. Update it first.').waitFor();
    assert.equal(await window.getByRole('link', {name: 'Hosts'}).getAttribute('href'), '#hosts');
    await save();
    await window.getByText('Not saved: your settings file has a mistake.').waitFor();
    // Where it is, and no word of the file or of the parser.
    await window.getByText('Line 3, column 1.', {exact: true}).waitFor();
    assert.equal(await window.getByText(/expected a table/).count(), 0);
    assert.equal(await window.getByRole('link', {name: 'Findings'}).count(), 0);
    await save();
    await window.getByText('Not sent: this version of agent-fleet cannot do it yet.').waitFor();
    await save();
    await window.getByText('Not saved: the repository’s file on main says that already').waitFor();
    // A reason with no place has no second line.
    await save();
    await window.getByText('Not saved: your settings file has a mistake.').waitFor();
    assert.equal(await window.getByText(/^Line \d/).count(), 0);
  }, /409/);
});
// #2881: at 1200 the table shows whether a goal moves, and gives away a goal nobody answers for.
test('at 1200 px “Last moved” is in sight, and a goal without a lead has the goal page’s window', () =>
  open('#tab=goals&token=good', {viewport: {width: 1200, height: 800}}, async tab => {
    await tab.getByRole('columnheader', {name: 'Last moved'}).first().waitFor();
    assert.equal(await tab.getByRole('columnheader', {name: 'Blocked'}).count(), 0);
    await tab.getByRole('img', {name: 'Tasks: 38 done, 2 with an agent, 2 held, 22 not begun'}).waitFor();
    const header = (await tab.getByRole('columnheader', {name: 'Last moved'}).first().boundingBox())!;
    assert.ok(header.x + header.width <= 1200, `cut off: ${header.x + header.width}`);
    await tab.getByText('Has not moved for 6 days: its agent waits for a review').waitFor();
    await fits(tab);
    await tab.getByRole('button', {name: 'Give to another'}).first().waitFor();
    await tab.getByRole('button', {name: 'Give to a lead'}).first().click();
    await tab.getByRole('dialog', {name: 'Who answers for this goal?'}).waitFor();
  }));

test('the give window says who gets the goal, and a lead that has it already closes it (#2881)', () =>
  open('#tab=goals&token=good', {viewport: {width: 1200, height: 800}}, async tab => {
    await tab.route('**/board/goals', route => route.fulfill({status: 409, json: {error: `${route.request().postDataJSON().lead} has goal:returns already`}}));
    await tab.getByRole('button', {name: 'Give to a lead'}).first().click({timeout: 6000});
    const window = tab.getByRole('dialog');
    await window.getByText('The coordinator picks a lead, or starts a new one.').waitFor({timeout: 6000});
    assert.equal(await window.getByText(/confirmed/).count(), 0);
    await window.getByRole('combobox', {name: 'Lead'}).click({timeout: 6000});
    const chosen = tab.getByRole('option').nth(1);
    const name = (await chosen.innerText()).trim();
    await chosen.click({timeout: 6000});
    await window.getByText(`${name} is told at once.`).waitFor({timeout: 6000});
    await window.getByRole('button', {name: 'Give', exact: true}).click({timeout: 6000});
    await window.getByText(`Not given: ${name} leads this goal already.`).waitFor({timeout: 6000});
    assert.equal(await window.getByRole('button', {name: 'Try again'}).count(), 0);
    await window.getByRole('button', {name: 'Close', exact: true}).last().click({timeout: 6000});
    await window.waitFor({state: 'hidden'});
  }, /409/));

test('narrower than the table, what does not move is said under the goal too', () =>
  open('#tab=goals&token=good', {viewport: {width: 1000, height: 800}}, async tab => {
    await tab.getByText('Has not moved for 6 days').waitFor();
    await fits(tab);
  }));

test('at 390 px the list says the same in words, with no button', () =>
  open('#tab=goals&token=good', PHONE, async tab => {
    await tab.getByText('Has not moved for 6 days').waitFor();
    assert.equal(await tab.getByRole('button', {name: /^Give to/}).count(), 0);
    await fits(tab);
  }));

const SEEN = [{decision: 'What a user sees', key: 'user_sees', who: 'You', source: 'Default'}, {decision: 'Shared test server', key: 'test_server', who: 'Goal lead', source: 'Default'}];

test('a project that stops being readable says why in its row, and its old answer goes', () => {
  const names = board.goals!.projects.map(p => p.name);
  rules = (project: string) => ({project, mode: {word: 'never', from: 'yours'}, rows: SEEN, models: [], writes: true});
  return open('#tab=goals&token=good', COMPUTER, async tab => {
    await tab.evaluate(() => void (location.hash = 'rules'));
    await tab.getByText('People, not the fleet').nth(names.length - 1).waitFor();
    await tab.route('**/board/goals/rules?project=*', route => route.fulfill({status: 409, json: {error: 'fleet.toml: expected a table'}}));
    await tab.clock.runFor(21_000);
    await tab.getByText('Cannot be read: fleet.toml: expected a table').nth(names.length - 1).waitFor();
    assert.equal(await tab.getByText('People, not the fleet').count(), 0);
    await tab.getByRole('main').getByRole('link', {name: 'storefront', exact: true}).click();
    await tab.getByText('fleet.toml: expected a table. Asking again.', {exact: true}).waitFor();
  }, /409/);
});

test('“Try again” under the merge mode sends the choice on the screen', () => {
  rules = {project: 'storefront', mode: {word: 'ask', from: 'yours'}, rows: SEEN, writes: true};
  return open('#tab=goals&token=good', COMPUTER, async tab => {
    const posted: unknown[] = [];
    await tab.route('**/board/goals/rules/save', route => (posted.push(route.request().postDataJSON()), route.fulfill({status: 409, json: {error: 'no'}})));
    await tab.evaluate(() => void (location.hash = 'rules/storefront'));
    await tab.getByRole('radio', {name: /^Leads decide/}).click();
    await tab.getByRole('button', {name: 'Save', exact: true}).click();
    await tab.getByText('Not saved: no').waitFor();
    await tab.getByRole('radio', {name: /^The fleet does not merge/}).click();
    await tab.getByRole('button', {name: 'Try again'}).click();
    await tab.getByText('Not saved: no').waitFor();
    assert.deepEqual(posted.map(p => (p as {mode: string}).mode), ['leads', 'never']);
    // Back at what holds there is nothing to send again.
    await tab.getByRole('radio', {name: /^Ask me every time/}).click();
    assert.equal(await tab.getByRole('button', {name: 'Try again'}).count(), 0);
  }, /409/);
});

test('a waiting Save says so with its link, and the choice that holds asks the hub', () => {
  const waits = {number: 8, url: 'https://example.com/8', value: 'leads', is: 'open'};
  const rows = [{...SEEN[0]!, waits: {number: 9, url: 'https://example.com/9', value: 'lead', is: 'open'}}];
  rules = {project: 'storefront', mode: {word: 'ask', from: 'yours'}, waits, rows, writes: true};
  return open('#tab=goals&token=good', COMPUTER, async tab => {
    const posted: unknown[] = [];
    await tab.route('**/board/goals/rules/save', route => (posted.push(route.request().postDataJSON()), route.fulfill({status: 409, json: {error: 'close it there'}})));
    await tab.evaluate(() => void (location.hash = 'rules/storefront'));
    await tab.getByText('Pull request #8(opens in new tab) waits for “Leads decide”. Closing it there takes it back.').waitFor();
    await tab.getByRole('button', {name: 'Save', exact: true}).click();
    await tab.getByText('Not saved: close it there').waitFor();
    await tab.getByRole('button', {name: 'Change', exact: true}).click();
    const window = tab.getByRole('dialog', {name: 'What a user sees'});
    await window.getByText('Pull request #9(opens in new tab) waits for “Goal lead”. Closing it there takes it back.').waitFor();
    await window.getByRole('button', {name: 'Save'}).click();
    await window.getByText('Not saved: close it there').waitFor();
    assert.deepEqual(posted, [{project: 'storefront', mode: 'ask'}, {project: 'storefront', key: 'user_sees', who: 'you'}]);
  }, /409/);
});

test('after its pull request is closed “Save” is on again without a reload', () => {
  const held = {project: 'storefront', mode: {word: 'ask', from: 'yours'}, rows: SEEN, writes: true};
  const pr = (is: string) => ({...held, waits: {number: 8, url: 'https://example.com/8', value: 'leads', is}});
  rules = held;
  return open('#tab=goals&token=good', COMPUTER, async tab => {
    await tab.route('**/board/goals/rules/save', route => ((rules = pr('open')), route.fulfill({json: {}})));
    await tab.evaluate(() => void (location.hash = 'rules/storefront'));
    await tab.getByRole('radio', {name: /^Leads decide/}).click();
    const save = tab.getByRole('button', {name: 'Save', exact: true});
    await save.click();
    await tab.clock.runFor(4000);
    await tab.getByText('waits for “Leads decide”', {exact: false}).waitFor();
    assert.equal(await save.isDisabled(), true);
    rules = pr('closed');
    await tab.clock.runFor(21_000);
    await tab.getByText('was closed', {exact: false}).waitFor();
    assert.equal(await save.isDisabled(), false);
  });
});

test('a late answer of a row’s Save is its row’s, not the open window’s', () => {
  rules = {project: 'storefront', rows: SEEN, writes: true};
  return open('#tab=goals&token=good', COMPUTER, async tab => {
    const waiting: ((status: number) => Promise<void>)[] = [];
    await tab.route('**/board/goals/rules/save', route => void waiting.push(status => route.fulfill({status, json: status === 200 ? {} : {error: 'late no'}})));
    await tab.evaluate(() => void (location.hash = 'rules/storefront'));
    const changes = tab.getByRole('button', {name: 'Change', exact: true});
    for (const status of [409, 200]) {
      await changes.first().click();
      const first = tab.getByRole('dialog', {name: 'What a user sees'});
      await first.getByRole('radio', {name: /^Goal lead/}).check();
      await first.getByRole('button', {name: 'Save'}).click();
      await first.getByRole('button', {name: 'Cancel'}).click();
      await changes.nth(1).click();
      const second = tab.getByRole('dialog', {name: 'Shared test server'});
      await second.waitFor();
      await waiting.shift()!(status);
      if (status === 409) await tab.getByText('Not saved: late no').waitFor();
      await tab.clock.runFor(1000);
      assert.equal(await second.count(), 1);
      assert.equal(await second.getByText('Not saved: late no').count(), 0);
      await second.getByRole('button', {name: 'Cancel'}).click();
    }
  }, /409/);
});

// What the top tells a person to do with a wait of theirs, and when the page says the whole goal
// stands still.
for (const [name, seat, next] of [['with a pane', true, 'Next: tell checkout-lead in its pane'], ['with none', false, 'Next: tell checkout-lead in its window, on the computer studio.']] as const) {
  test(`a goal that only waits for you, ${name}: it says whom to tell, and that the goal is on hold`, () => {
    const {counts} = goalPage();
    page = {...goalPage(), asks: [], waits: 1, forYou: [{id: 'w1', what: 'On hold until the interview.', since: new Date().toISOString()}], counts: {...counts, working: 0}, tasks: goalPage().tasks.filter(t => t.kind !== 'working')};
    board = {...withGoals(), state: {...withGoals().state, agents: {[agent('checkout-lead')]: {host: 'studio', state: 'idle', since: new Date().toISOString()}}}} as never;
    panes = seat ? [SEAT] : [];
    return open('#tab=goals&token=good', COMPUTER, async tab => {
      await tab.getByRole('link', {name: new RegExp(WORDS)}).click();
      await tab.getByText(next, {exact: true}).waitFor();
      await tab.getByRole('heading', {name: 'The goal is on hold'}).waitFor();
    });
  });
}

test('one question, said at the top, is not listed under it', () => {
  page = {...goalPage(), forYou: [], waits: 1};
  board = {...board, inbox: [{id: 'q1', ask: {by: agent('checkout-lead'), question: 'What should the order button say?', since: new Date().toISOString()} as never}]};
  return open('#tab=goals&token=good', COMPUTER, async tab => {
    await tab.getByRole('link', {name: new RegExp(WORDS)}).click();
    await tab.getByRole('link', {name: 'Choose'}).waitFor();
    assert.equal(await tab.getByText('Also waits for you').count(), 0);
    assert.equal(await tab.getByRole('heading', {name: 'The goal is on hold'}).count(), 0);
  });
});

test('a gone lead is not counted as waiting for you, and the top still says what runs', () => {
  page = {...goalPage(), asks: [], forYou: [], waits: 0, lead: {agent: agent('release-lead'), gone: true}};
  return open('#tab=goals&token=good', COMPUTER, async tab => {
    await tab.getByRole('link', {name: new RegExp(WORDS)}).click();
    await tab.getByText('3 tasks run.', {exact: true}).waitFor();
    assert.equal(await tab.getByText('Waits for you:', {exact: false}).count(), 0);
  });
});

const now = () => new Date().toISOString();
const question = (id: string, words: string) => ({id, ask: {by: agent('checkout-lead'), question: words, since: now()} as never});
const goalOf = () => ({...goalPage(), asks: [], forYou: [], waits: 0});
const toGoal = async (tab: Page) => tab.getByRole('link', {name: new RegExp(WORDS)}).click();
const see = (tab: Page, words: string) => tab.getByText(words, {exact: true}).waitFor();

test('a task that waits for you does not run: the top, the map and the hold say the same', () => {
  const [working] = goalPage().tasks.filter(t => t.kind === 'working');
  page = {...goalOf(), waits: 1, forYou: [{id: 'w1', what: 'Look at the button.', pr: working!.pr, since: now()}], tasks: [working]};
  return open('#tab=goals&token=good', COMPUTER, async tab => {
    await toGoal(tab);
    await see(tab, 'Waits for you: 1 · Nothing runs.');
    await tab.getByRole('heading', {name: 'The goal is on hold'}).waitFor();
    await tab.getByRole('heading', {name: 'Waits for you 1'}).waitFor();
  });
});

test('a question holds the task it names, of two with one address', () => {
  const [first] = goalPage().tasks.filter(t => t.kind === 'working');
  const tasks = [first!, {...first!, id: 'task:acme/storefront#2', title: 'The other half'}];
  page = {...goalOf(), waits: 1, asks: [{id: 'q1', holds: {title: first!.title, url: first!.url, task: 'task:acme/storefront#2'}}], tasks};
  board = {...board, inbox: [question('q1', 'Which half first?')]};
  return open('#tab=goals&token=good', COMPUTER, async tab => {
    await toGoal(tab);
    await tab.getByText('One choice of yours holds 1 task', {exact: false}).waitFor();
    await tab.getByRole('heading', {name: 'Waits for you 1'}).waitFor();
    await tab.getByRole('heading', {name: 'In work 1'}).waitFor();
  });
});

for (const [name, askedAt, next] of [['', undefined, 'Next: give it to a lead'], [', the coordinator asked', new Date().toISOString(), 'Next: the coordinator names one, or give it to a lead yourself']] as const) {
  test(`a goal with no lead${name}: the top says so and gives it to one`, () => {
    page = {...goalOf(), lead: undefined};
    board = {...board, goals: {...board.goals!, rows: board.goals!.rows.map(r => (r.id === CHECKOUT ? {...r, lead: undefined, askedAt} : r))}};
    return open('#tab=goals&token=good', COMPUTER, async tab => {
      await toGoal(tab);
      await tab.getByRole('heading', {name: 'No lead yet.'}).waitFor();
      await see(tab, next);
      await tab.locator('[data-top]').getByRole('button', {name: 'Give to a lead'}).waitFor();
      assert.equal(await tab.getByText('Nothing waits for you.').count(), 0);
    });
  });
}

for (const [name, more] of [
  ['nothing waits', {}],
  ['the words wait for a yes', {words: {...goalPage().words, canAccept: true}}],
  ['there is no lead', {lead: undefined}],
  ['the lead is gone', {lead: {agent: agent('release-lead'), gone: true}}],
  ['a wait of yours is on top', {waits: 1, forYou: [{id: 'w1', what: 'On hold.', since: new Date().toISOString()}]}],
  ['a question is on top', {waits: 1, asks: [{id: 'q1'}]}],
  ['the goal is said to be reached', {phase: 'closing', waits: 1, closing: closing()}],
  ['a change is asked for', {waits: 1, change: change()}],
  ['something waits that the top cannot name', {waits: 1}],
] as const) {
  test(`the lead’s last words are on the page once where ${name}`, () => {
    page = {...goalOf(), ...more, said: {text: 'Half of it is done.', at: now()}};
    return open('#tab=goals&token=good', COMPUTER, async tab => {
      await toGoal(tab);
      await tab.locator('[data-top]').waitFor();
      await tab.getByText('Half of it is done.', {exact: false}).waitFor();
      assert.equal(await tab.getByText('Half of it is done.', {exact: false}).count(), 1);
    });
  });
}

test('a yes to the words still asked: the top has the one press for it', () => {
  const {words} = goalPage();
  page = {...goalOf(), words: {...words, canAccept: true}};
  return open('#tab=goals&token=good', COMPUTER, async tab => {
    await toGoal(tab);
    await tab.getByRole('heading', {name: 'The words wait for your yes.'}).waitFor();
    await tab.locator('[data-top]').getByRole('button', {name: 'Yes, start'}).waitFor();
    assert.equal(await tab.getByRole('button', {name: 'Yes, start'}).count(), 1);
    assert.equal(await tab.getByText('Nothing waits for you.').count(), 0);
  });
});

for (const [phase, head] of [['reached', 'Reached 24 Dec'], ['dropped', 'Dropped']] as const) {
  test(`a ${phase} goal’s last box says so, and asks for no yes`, () => {
    const {words} = goalPage();
    page = {...goalOf(), phase, words: {...words, known: undefined}, steps: phase === 'reached' ? [{is: 'close', mark: 'done', at: '2026-12-24T12:00:00Z'}] : []};
    return open('#tab=goals&token=good', COMPUTER, async tab => {
      await toGoal(tab);
      await tab.getByRole('heading', {name: head, exact: true}).waitFor();
      assert.equal(await tab.getByText('Your yes to close').count(), 0);
      assert.equal(await tab.getByRole('heading', {name: 'Reached', exact: true}).count(), 0);
    });
  });
}

test('a question typed into stays when it becomes the top’s', () => {
  page = {...goalOf(), waits: 2, forYou: [{id: 'w1', what: 'On hold until the interview.', since: now()}], asks: [{id: 'q1'}]};
  board = {...board, inbox: [question('q1', 'What should the order button say?')]};
  return open('#tab=goals&token=good', COMPUTER, async tab => {
    await toGoal(tab);
    // By name: the list this page is opened from has a field of its own.
    const field = tab.getByRole('textbox', {name: 'Your answer'});
    await field.pressSequentially('Buy');
    page = {...(page as object), waits: 1, forYou: []};
    await tab.getByRole('link', {name: 'Choose'}).waitFor();
    assert.equal(await field.inputValue(), 'Buy');
    assert.equal(await field.evaluate(node => node === document.activeElement), true);
    assert.equal(await tab.getByText('Also waits for you').count(), 0);
  });
});

test('at 390 px the names and “n more” of the map are high enough, and the focus follows “n more”', () => {
  const [first] = goalPage().tasks.filter(t => t.kind === 'working');
  const names = ['checkout-lead', 'review-233', 'checkout-tax-rates', 'order-button-words', 'checkout-card-field'];
  const tasks = Array.from({length: 5}, (_, i) => ({...first!, id: `task:acme/storefront#${i}`, title: `Step ${i}`, agents: i ? [] : names.map(name => ({agent: agent(name), does: 'has the task'}))}));
  page = {...goalOf(), tasks};
  return open('#tab=goals&token=good', PHONE, async tab => {
    await toGoal(tab);
    // The page puts the focus on its heading once: before that it takes it from a press.
    await tab.waitForFunction(() => document.activeElement?.textContent?.startsWith('A customer can pay'));
    const map = tab.locator('[data-tasks]');
    const tall = async (name: string) => {
      const links = map.getByRole('link', {name, exact: true});
      // A name is a link once the page knows where it leads, a moment after the goal is drawn.
      await links.first().waitFor();
      const presses = await links.all();
      assert.ok(presses.length, `${name} is there`);
      for (const press of presses) assert.ok((await press.boundingBox())!.height >= 43, name);
    };
    await tall('checkout-lead');
    await tall('2 more');
    await map.getByRole('link', {name: '2 more'}).first().press('Enter');
    await tab.waitForFunction(() => document.activeElement?.textContent?.includes('order-button-words'));
    await map.getByRole('link', {name: '2 more'}).press('Enter');
    await tab.waitForFunction(() => document.activeElement?.tagName === 'LI' && document.activeElement.textContent?.includes('Step 3'));
  });
});
