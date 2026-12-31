// The Agents page's line opens to who is free and what is next (#2576), also when everybody works;
// with no work that has nobody there is nothing to open.
import assert from 'node:assert/strict';
import {test} from 'node:test';
import type {AtRest} from '../src/atRest.ts';
import {fakeHub} from './harness.ts';

const since = new Date(Date.now() - 2 * 3600e3).toISOString();
const [free, asks] = ['agent:studio/shop/export', 'agent:studio/shop/labels'];
const maps = Object.fromEntries(['asks', 'blockers', 'episodes', 'gates', 'hosts', 'mail', 'resources', 'tasks', 'worktrees'].map(name => [name, {}]));
const agents = Object.fromEntries([free, asks].map(id => [id, {state: 'idle', host: 'studio', since}]));
const roles = {[free]: {level: 'implementer', lead: 'agent:studio/shop/shop-lead'}};
const none = {up: 2, working: 0, blocked: 0, waits: 0, free: 0, unexplained: 0, full: 0, over: 0, leads: 0, unknown: 0};
const url = 'https://github.com/acme/shop/issues/61';
const rest: AtRest = {
  agents: {[free]: {kind: 'free'}, [asks]: {kind: 'waits', why: 'waits: your answer'}},
  counts: {...none, waits: 1, free: 1},
  nobody: {n: 1, issues: true, next: [{name: 'acme/shop#61', title: 'Prices with tax', url}]},
};
let served: AtRest = rest;
const {open} = fakeHub(path => (path === '/board' ? {state: {...maps, agents, roles}, findings: [], inbox: [], rest: served} : undefined));

test('a row says why its agent rests, and the line opens to the free one and the next task', () =>
  open('#tab=agents&token=good', {}, async page => {
    await page.getByText('2 up: 1 waits with a reason, 1 free. 1 task has nobody.').waitFor();
    await page.getByRole('row', {name: /labels/}).getByText('waits: your answer').waitFor();
    const next = page.getByRole('link', {name: /shop#61/});
    assert.equal(await next.isVisible(), false);
    await page.getByText('Who is free, and what is next').click();
    await page.getByText('export, under shop-lead, has rested for 2 h.').waitFor();
    assert.equal(await next.getAttribute('href'), url);
  }));

test('it opens also when everybody works, and not when all work has somebody', async () => {
  served = {agents: {}, counts: {...none, working: 2}, nobody: rest.nobody};
  await open('#tab=agents&token=good', {}, async page => {
    await page.getByText('What is next', {exact: true}).click();
    await page.getByRole('link', {name: /shop#61/}).waitFor();
  });
  served = {...served, nobody: {n: 0, issues: true, next: []}};
  await open('#tab=agents&token=good', {}, async page => {
    await page.getByText('2 up: 2 working.', {exact: true}).waitFor();
    assert.equal(await page.getByText('What is next').count(), 0);
  });
});
