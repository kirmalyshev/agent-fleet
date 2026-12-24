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
