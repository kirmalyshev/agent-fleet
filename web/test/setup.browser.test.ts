import assert from 'node:assert/strict';
import {beforeEach, test} from 'node:test';
import {cleanupTask} from '../src/cleanup.ts';
import {STATS, rest} from './fleetFixture.ts';
import {polled, soon} from './clock.ts';
import {fakeHub, overflow} from './harness.ts';

const REPO = 'acme/storefront-checkout-and-payments-service';
const WARN = /An agent can now set up/;
const served = (more: object = {}) => ({repo: REPO, hosts: ['studio', 'mini'], agent: null as string | null, waits: null as string | null, ...more});
const withHub = () => ({...rest(), given: {coordinator: 'agent:studio/fleet/lead' as string | null, sent: [] as object[], repos: [served()]}});
let data = withHub();
const {open: visit} = fakeHub(path => (path === '/board' ? data : path === '/stats' ? STATS : undefined));
/** The hub has no `/disk`, as an older one: the browser says so. */
const open = (hash: string, options: import('playwright').BrowserContextOptions, run: (page: import('playwright').Page) => Promise<void>) =>
  visit(hash, options, run, /404|409/);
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
    // As the hub: the repository waits for its agent from the next board on.
    if (said.status === 200) data.given.repos = [served({waits: task.press})];
    return route.fulfill(said);
  });
  return sent;
}
const button = (tab: import('playwright').Page, name: string) => tab.getByRole('button', {name, exact: true});

test('the first press only asks, a double click or a held Enter sends nothing, and one press sends one task', () =>
  open('#tab=hosts&token=good', {}, async tab => {
    const sent = await tasks(tab);
    await button(tab, 'Set up cleanup…').click();
    await tab.getByText(WARN).waitFor();
    assert.equal(await tab.evaluate(() => document.activeElement?.textContent), 'Cancel');
    await button(tab, 'Yes, set it up').focus();
    await tab.keyboard.down('Enter');
    await tab.keyboard.down('Enter');
    await tab.keyboard.up('Enter');
    assert.equal(sent.length, 0, 'within the first moment nothing is taken');
    await button(tab, 'Cancel').click();
    await button(tab, 'Set up cleanup…').dblclick();
    assert.equal(sent.length, 0, 'the second click of a double one');
    await tab.clock.runFor(1000);
    await button(tab, 'Yes, set it up').click();
    await tab.getByText('Cleanup scripts: with the coordinator').waitFor();
    assert.equal(sent.length, 1);
    assert.equal(sent[0].text, cleanupTask(REPO, 'studio'));
  }));

test('a refused press says why and is sent again under the same id', () =>
  open('#tab=hosts&token=good', {}, async tab => {
    let refused = true;
    const sent = await tasks(tab, () => (refused ? {status: 409, json: {error: 'no coordinator is up'}} : {status: 200, json: {id: 'm1'}}));
    await button(tab, 'Set up cleanup…').click();
    await tab.clock.runFor(1000);
    await button(tab, 'Yes, set it up').click();
    await tab.getByText('Not sent: no coordinator is up').waitFor();
    refused = false;
    await button(tab, 'Try again').click();
    await tab.getByText('Cleanup scripts: with the coordinator').waitFor();
    assert.equal(sent.length, 2);
    assert.equal(sent[1].press, sent[0].press);
  }));

test('a repository that has its scripts is offered none, and a task sent for it is over (#1902)', async () => {
  data.given.repos = [served({has: true, waits: 'p1'})];
  await open('#tab=hosts&token=good', {}, async tab => {
    await tab.getByText('Cleanup scripts: in the repository').waitFor();
    assert.equal(await button(tab, 'Set up cleanup…').count(), 0);
    assert.equal(await tab.getByText('with the coordinator').count(), 0);
  });
});

test('the hub’s answer names the agent, and no coordinator turns the button off in words', async () => {
  data.given.repos = [served({agent: 'agent:studio/storefront/scripts-acme-storefront'})];
  await open('#tab=hosts&token=good', {}, async tab => {
    await tab.getByText('Cleanup scripts:').getByRole('link', {name: 'scripts-acme-storefront'}).waitFor();
    assert.equal(await button(tab, 'Set up cleanup…').count(), 0);
    data.given = {coordinator: null, sent: [], repos: [served()]};
    await soon(tab, tab.getByText('No coordinator is up').waitFor());
    assert.equal(await button(tab, 'Set up cleanup…').isDisabled(), true);
  });
});

test('an older hub gives no repositories, and the filter keeps an open question', async () => {
  await open('#tab=hosts&token=good', {}, async tab => {
    await button(tab, 'Set up cleanup…').click();
    await tab.getByPlaceholder('Filter').fill('nothing of that name');
    await tab.getByText(WARN).waitFor();
    await button(tab, 'Cancel').click();
    await tab.getByText(REPO).waitFor({state: 'hidden'});
  });
  delete (data.given as {repos?: object}).repos;
  await open('#tab=hosts&token=good', {}, async tab => {
    await tab.getByText('mini').first().waitFor();
    assert.equal(await tab.getByText('Repositories').count(), 0);
  });
});

test('a refusal stays while another repository has its agent, and under a filter', () => {
  data.given.repos = [served({repo: 'acme/a', agent: 'agent:studio/a/scripts-acme-a'}), served({repo: 'acme/b'})];
  return open('#tab=hosts&token=good', {}, async tab => {
    await tab.route('**/board/task', route => route.fulfill({status: 409, json: {error: 'refused by the hub'}}));
    await button(tab, 'Set up cleanup…').click();
    await tab.clock.runFor(1000);
    await button(tab, 'Yes, set it up').click();
    await tab.getByText('Not sent: refused by the hub').waitFor();
    // Past a poll asked after the refusal.
    await polled(tab);
    await polled(tab);
    await tab.getByPlaceholder('Filter').fill('acme/a');
    await tab.getByText('Not sent: refused by the hub').waitFor();
    assert.equal(await button(tab, 'Try again').count(), 1);
  });
});

test('the board’s keys work from these buttons, and Cancel and Escape give the focus back', () =>
  open('#tab=hosts&token=good', {}, async tab => {
    const focused = () => tab.evaluate(() => document.activeElement?.textContent);
    await button(tab, 'Set up cleanup…').click();
    await button(tab, 'Cancel').click();
    await tab.clock.runFor(1000);
    assert.equal(await focused(), 'Set up cleanup…');
    await tab.keyboard.press('Enter');
    await tab.getByText(WARN).waitFor();
    await tab.keyboard.press('Escape');
    await tab.getByText(WARN).waitFor({state: 'hidden'});
    await tab.clock.runFor(1000);
    assert.equal(await focused(), 'Set up cleanup…');
    await tab.keyboard.press('Control+k');
    await tab.getByRole('dialog').waitFor();
  }));

test('on a phone the buttons are 44 px high and nothing runs off the side', () =>
  open('#tab=hosts&token=good', {viewport: {width: 390, height: 844}, hasTouch: true}, async tab => {
    for (const name of ['Set up cleanup…']) {
      assert.ok((await button(tab, name).boundingBox())!.height >= 44);
    }
    const words = await button(tab, 'Set up cleanup…').evaluate(node => {
      // The words themselves: the button also holds layers that reach past them.
      const range = document.createRange();
      range.selectNodeContents(document.createTreeWalker(node, NodeFilter.SHOW_TEXT).nextNode()!);
      return range.getBoundingClientRect().left;
    });
    const name = await tab.getByText(REPO).first().boundingBox();
    assert.ok(Math.abs(words - name!.x) <= 1, `the words at ${words}, the row's at ${name!.x}`);
    const cut = await button(tab, 'Set up cleanup…').evaluate(node => [...node.querySelectorAll('*')].some(n => n.scrollWidth > n.clientWidth + 1 && getComputedStyle(n).textOverflow === 'ellipsis'));
    assert.equal(cut, false, 'the label is whole');
    await button(tab, 'Set up cleanup…').tap();
    await tab.getByText(WARN).waitFor();
    for (const name of ['Yes, set it up', 'Cancel']) assert.ok((await button(tab, name).boundingBox())!.height >= 44, name);
    assert.deepEqual(await overflow(tab), []);
  }));

test('an open question is still there after a reload, takes no focus, and the yes sends the task', () =>
  open('#tab=hosts&token=good', {}, async tab => {
    const sent = await tasks(tab);
    await button(tab, 'Set up cleanup…').click();
    await tab.getByText(WARN).waitFor();
    // As Refresh for a new version does (#1963).
    await tab.reload();
    await tab.getByText(WARN).waitFor();
    assert.notEqual(await tab.evaluate(() => document.activeElement?.textContent), 'Cancel');
    await button(tab, 'Yes, set it up').click();
    await tab.getByText('Cleanup scripts: with the coordinator').waitFor();
    assert.equal(sent.length, 1);
    assert.equal(sent[0].text, cleanupTask(REPO, 'studio'));
  }));
