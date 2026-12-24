import assert from 'node:assert/strict';
import {test} from 'node:test';
import {BOARD} from './fixture.ts';
import {fakeHub, overflow} from './harness.ts';

const A = (name: string) => `agent:studio/shop/${name}`;
const agent = (state: string) => ({host: 'studio', state, since: new Date(Date.now() - 60_000).toISOString()});
const board = {
  ...BOARD,
  state: {
    ...BOARD.state,
    agents: {[A('checkout-lead')]: agent('idle'), [A('pay-button')]: agent('working'), [A('coupon-rounding')]: agent('blocked')},
    roles: {[A('checkout-lead')]: {level: 'domain-lead'}},
    episodes: {},
  },
  under: {[A('pay-button')]: A('checkout-lead'), [A('coupon-rounding')]: A('checkout-lead')},
};
const hub = fakeHub(path => (path === '/board' ? board : undefined));

for (const width of [1440, 390])
  test(`a team is folded, opens, stays open over a reload, and a filter opens it only while it holds (${width})`, () =>
    hub.open('#tab=agents&token=good', {viewport: {width, height: 900}}, async tab => {
      const member = tab.getByText('pay-button', {exact: true});
      await tab.getByText('team of 2 · 1 working · 1 stuck').waitFor();
      await tab.getByText('coupon-rounding: blocked').waitFor();
      assert.equal(await member.count(), 0);
      const filter = tab.getByRole('textbox', {name: 'Filter'});
      await filter.fill('pay-button');
      await member.waitFor();
      await filter.fill('');
      await member.waitFor({state: 'detached'});
      await tab.getByRole('row', {name: /checkout-lead/}).getByRole('button').first().click();
      await member.waitFor();
      await tab.reload();
      await member.waitFor();
      assert.deepEqual(await overflow(tab), []);
    }));

const cards = {
  ...board,
  state: {...board.state, tasks: {'task:acme/shop#7': {title: 'The pay button is cut off', since: new Date().toISOString(), phase: {kind: 'owned', sub: 'working', owner: A('pay-button')}}}},
};
const kanban = fakeHub(path => (path === '/board' ? cards : undefined));

for (const width of [1440, 390])
  test(`a Kanban card names the lead; the agent is in its details, which a filter for it opens (${width})`, () =>
    kanban.open('#tab=kanban&token=good', {viewport: {width, height: 900}}, async tab => {
      const card = tab.locator('[data-row]', {hasText: 'acme/shop#7'});
      await card.getByText('checkout-lead').waitFor();
      const agent = card.getByText('agent pay-button');
      assert.equal(await agent.isVisible(), false);
      await tab.getByRole('textbox', {name: 'Filter'}).fill('pay-button');
      await agent.waitFor();
      await tab.getByRole('textbox', {name: 'Filter'}).fill('');
      await agent.waitFor({state: 'hidden'});
      await card.getByText('Details').click();
      await agent.waitFor();
      assert.deepEqual(await overflow(tab), []);
    }));

const tree = (path: string) => ({state: {host: 'studio', repo: '/code/shop', path, branch: path.split('/').pop(), last_commit: new Date().toISOString(), unpushed: 1}});
const places = {
  ...cards,
  state: {
    ...cards.state,
    worktrees: {w1: tree('/code/shop/.worktrees/narrow-window')},
    resources: {'lock:studio/build': {holder: {scope: A('pay-button'), pid: 1, cwd: '/code/shop', since: new Date().toISOString()}, waiting: []}},
  },
  worktree_of: {[A('pay-button')]: 'w1'},
};
const rows = fakeHub(path => (path === '/board' ? places : undefined));

for (const width of [1440, 390]) {
  test(`a team’s worktrees fold under its lead in the Tree, and a filter opens them while it holds (${width})`, () =>
    rows.open('#tab=tree&token=good', {viewport: {width, height: 900}}, async tab => {
      await tab.getByText('checkout-lead’s team').first().waitFor();
      await tab.getByText('1 unsaved').first().waitFor();
      const branch = tab.getByText('narrow-window', {exact: true});
      assert.equal(await branch.count(), 0);
      const filter = tab.getByRole('textbox', {name: 'Filter'});
      await filter.fill('pay-button');
      await branch.waitFor();
      await filter.fill('');
      await branch.waitFor({state: 'hidden'});
      assert.deepEqual(await overflow(tab), []);
    }));
  for (const [name, where] of [['worktrees', 'a worktree’s row'], ['resources', 'a lock’s row']])
    test(`${where} names the lead, the agent in its details (${width})`, () =>
      rows.open(`#tab=${name}&token=good`, {viewport: {width, height: 900}}, async tab => {
        await tab.getByText('checkout-lead').first().waitFor();
        const agent = tab.getByText('agent pay-button');
        assert.equal(await agent.isVisible(), false);
        await tab.getByText('Details').click();
        await agent.waitFor();
      }));
}

for (const width of [1440, 390])
  test(`the Tasks tab shows and filters by the lead; the agent’s name still finds the task (${width})`, () =>
    kanban.open('#tab=tasks&token=good', {viewport: {width, height: 900}}, async tab => {
      const row = tab.getByRole('row', {name: /acme\/shop#7/});
      await row.getByText('checkout-lead').waitFor();
      const agent = row.getByText('agent pay-button');
      assert.equal(await agent.isVisible(), false);
      await tab.getByRole('textbox', {name: 'Filter'}).fill('pay-button');
      await agent.waitFor();
      await tab.getByRole('combobox', {name: 'Owner'}).click();
      await tab.getByRole('option', {name: 'checkout-lead'}).waitFor();
      assert.equal(await tab.getByRole('option', {name: 'pay-button'}).count(), 0);
    }));
