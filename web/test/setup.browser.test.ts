import assert from 'node:assert/strict';
import {beforeEach, test} from 'node:test';
import {cleanupTask} from '../src/cleanup.ts';
import {fleet} from './fleetFixture.ts';
import {soon} from './clock.ts';
import {fakeHub, overflow} from './harness.ts';

const REPO = '/Users/dev/code/storefront-checkout-and-payments-service';
const WARN = /The coordinator starts one of your agents/;
const withHub = (coordinator: string | null = 'agent:studio/fleet/lead') => ({...fleet(), given: {coordinator, sent: [] as object[]}});
let data = withHub();
const {open} = fakeHub(path => (path === '/board' ? data : undefined));
beforeEach(() => {
  data = withHub();
});

/** Every post of a task, answered as `say` decides. */
async function tasks(tab: import('playwright').Page, say = () => ({status: 200, json: {id: 'm1'} as object})) {
  const sent: {press: string; text: string}[] = [];
  await tab.route('**/board/task', route => {
    const task = route.request().postDataJSON() as {press: string; text: string};
    sent.push(task);
    const said = say();
    // As the hub: a task it took is on its next board.
    if (said.status === 200) data.given.sent.unshift({id: 'm1', ...task, since: new Date().toISOString(), state: 'sent'});
    return route.fulfill(said);
  });
  return sent;
}
const button = (tab: import('playwright').Page, name: string) => tab.getByRole('button', {name, exact: true});

test('the first press only asks, a double click or a held Enter sends nothing, and one press sends one task', () =>
  open('#tab=tree&token=good', {}, async tab => {
    const sent = await tasks(tab);
    await button(tab, 'Set up cleanup…').click();
    await tab.getByText(WARN).waitFor();
    assert.equal(await tab.evaluate(() => document.activeElement?.textContent), 'Cancel');
    // The row kept its place: still open.
    await tab.getByText('2 quiet worktrees').waitFor();
    await button(tab, 'Start it').focus();
    await tab.keyboard.down('Enter');
    await tab.keyboard.down('Enter');
    await tab.keyboard.up('Enter');
    assert.equal(sent.length, 0, 'within the first moment nothing is taken');
    await button(tab, 'Cancel').click();
    await button(tab, 'Set up cleanup…').dblclick();
    assert.equal(sent.length, 0, 'the second click of a double one');
    await tab.clock.runFor(1000);
    await button(tab, 'Start it').click();
    await tab.getByText('Cleanup scripts: with the coordinator').waitFor();
    assert.equal(sent.length, 1);
    assert.equal(sent[0].text, cleanupTask('studio', REPO));
  }));

test('a refused press says why and is sent again under the same id', () =>
  open('#tab=tree&token=good', {}, async tab => {
    let refused = true;
    const sent = await tasks(tab, () => (refused ? {status: 409, json: {error: 'no coordinator is up'}} : {status: 200, json: {id: 'm1'}}));
    await button(tab, 'Set up cleanup…').click();
    await tab.clock.runFor(1000);
    await button(tab, 'Start it').click();
    await tab.getByText('Not sent: no coordinator is up').waitFor();
    refused = false;
    await button(tab, 'Try again').click();
    await tab.getByText('Cleanup scripts: with the coordinator').waitFor();
    assert.equal(sent.length, 2);
    assert.equal(sent[1].press, sent[0].press);
  }, /409/));

test('the hub’s own state names the agent, and no coordinator turns the button off in words', async () => {
  const agent = 'agent:studio/storefront/payments-reviewer';
  data.given.sent = [{id: 'm1', press: 'other', text: cleanupTask('studio', REPO), since: new Date().toISOString(), state: 'read', outcome: 'working', agents: [{id: agent, by: 'coordinator', host: 'studio', state: 'idle', tasks: []}]}];
  await open('#tab=tree&token=good', {}, async tab => {
    await tab.getByText('Cleanup scripts:').getByRole('link', {name: 'payments-reviewer'}).waitFor();
    assert.equal(await button(tab, 'Set up cleanup…').count(), 0);
    data.given = {coordinator: null, sent: []};
    await soon(tab, tab.getByText('No coordinator is up').waitFor());
    assert.equal(await button(tab, 'Set up cleanup…').isDisabled(), true);
  });
});

test('on a phone the buttons are 44 px high and nothing runs off the side', () =>
  open('#tab=tree&token=good', {viewport: {width: 390, height: 844}, hasTouch: true}, async tab => {
    for (const name of ['Set up cleanup…']) {
      assert.ok((await button(tab, name).boundingBox())!.height >= 44);
    }
    await button(tab, 'Set up cleanup…').tap();
    await tab.getByText(WARN).waitFor();
    for (const name of ['Start it', 'Cancel']) assert.ok((await button(tab, name).boundingBox())!.height >= 44, name);
    assert.deepEqual(await overflow(tab), []);
  }));
