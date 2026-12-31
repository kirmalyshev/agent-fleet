import {home, matches} from '../src/findings.ts';
import assert from 'node:assert/strict';
import {test} from 'node:test';

import {webUrl} from '../src/inbox.ts';
import {treeRows} from '../src/tree.ts';
import {worktreeRows} from '../src/worktrees.ts';
import {fleet} from './fleetFixture.ts';

test('the tree: worktrees by weight, quiet ones folded, counts, loose agents, unowned tasks', () => {
  const {repos, loose, unowned} = treeRows(fleet(), '');
  assert.equal(repos.length, 1);
  const [repo] = repos;
  assert.deepEqual([repo.name, repo.worktrees, repo.agents, repo.working, repo.unsaved, repo.findings], ['storefront-checkout-and-payments-service', 4, 2, 1, 2, 3]);
  assert.deepEqual(repo.active.map(w => [w.key, w.weight, w.isOpen]), [['w1', 0, true], ['w4', 2, true]]);
  assert.deepEqual(repo.quiet.map(w => w.key), ['w3', 'w2']);
  assert.equal(repo.quiet[1].isMain, true);
  assert.deepEqual(repo.active[0].agents[0].tasks.map(t => [t.name, t.state, t.blockers.length]), [['acme/storefront#418', 'working', 1]]);
  assert.deepEqual(loose.map(a => a.name), ['export-helper']);
  assert.deepEqual(unowned.map(t => t.name), ['acme/storefront#421']);
});

test('the tree filter matches a repository by its branches and agents, and loose rows by their own words', () => {
  const byBranch = treeRows(fleet(), 'MONTHLY-reports');
  assert.equal(byBranch.repos.length, 1);
  assert.deepEqual([byBranch.loose, byBranch.unowned], [[], []]);
  const byAgent = treeRows(fleet(), 'export-helper');
  assert.deepEqual([byAgent.repos.length, byAgent.loose.length], [0, 1]);
  assert.equal(treeRows(fleet(), 'delivery price').unowned.length, 1);
});

test('the worktrees: grouped by repository, quiet ones fold, processes of a deleted worktree come last', () => {
  const [repo, gone] = worktreeRows(fleet(), '');
  assert.deepEqual([repo.repo, gone.repo], ['storefront-checkout-and-payments-service', '']);
  assert.deepEqual(repo.shown.map(r => r.key), ['w1', 'w4']);
  assert.deepEqual(repo.quiet.map(r => r.key), ['w2', 'w3']);
  assert.deepEqual([gone.shown[0].branch, gone.shown[0].host, gone.shown[0].worktree], ['worktree deleted', 'mini', undefined]);
  assert.deepEqual(repo.shown[0].agents.map(id => id.split('/').pop()), ['checkout-implementer-with-a-very-long-name', 'payments-reviewer']);
  assert.deepEqual(repo.shown[0].tasks.map(t => [t.name, t.state]), [['acme/storefront#418', 'working']]);
  assert.deepEqual(repo.shown[1].tasks, []);
  assert.deepEqual(worktreeRows(fleet(), 'old-seasonal').map(g => g.quiet.map(r => r.key)), [['w3']]);
  assert.deepEqual(worktreeRows(fleet(), 'basket when the payment').map(g => g.shown.map(r => r.key)), [['w1']]);
});

test('the worktrees: the tasks of two agents in one worktree are newest first', () => {
  const data = fleet();
  const [first, second] = Object.keys(data.worktree_of!);
  const task = (owner: string, minute: number) => ({phase: {kind: 'owned', sub: 'working', owner} as never, title: `t${minute}`, since: `2026-01-01T00:0${minute}:00Z`});
  data.state.tasks = {'task:r/1': task(first, 1), 'task:r/4': task(first, 4), 'task:r/2': task(second, 2), 'task:r/3': task(second, 3)};
  const [repo] = worktreeRows(data, '');
  assert.deepEqual(repo.shown[0].tasks.map(t => t.name), ['r/4', 'r/3', 'r/2', 'r/1']);
});

test('paths show ~/, only http(s) is a link, an empty filter matches all', () => {
  assert.equal(home('/Users/dev/code/x + /home/ci/y'), '~/code/x + ~/y');
  assert.equal(webUrl('javascript:alert(1)'), false);
  assert.equal(webUrl('HTTPS://example.com'), true);
  assert.equal(matches('  ', 'anything'), true);
});

test('worktrees whose agents all stand under one lead fold under it, in the tree and by name in the table', () => {
  const data = fleet();
  const [busy, idle] = Object.keys(data.state.agents);
  const lead = 'agent:studio/storefront/checkout-lead';
  data.under = {[busy]: lead, [idle]: lead};
  const tree = treeRows(data, '');
  assert.deepEqual(tree.repos[0].teams.map(t => [t.name, t.rows.map(r => r.key), t.isFound]), [['checkout-lead', ['w1'], false]]);
  assert.ok(!tree.repos[0].active.some(row => row.key === 'w1'));
  assert.equal(treeRows(data, 'payments-reviewer').repos[0].teams[0].isFound, true);
  // Its findings are on its row while it is folded: the worktree's and its agents'.
  const [team] = tree.repos[0].teams;
  assert.equal(team.findings, data.findings.filter(f => ['w1', busy, idle].includes(f.subject)).length);
  assert.ok(team.findings > 0);
  const row = worktreeRows(data, '')[0].shown.find(r => r.key === 'w1')!;
  assert.deepEqual([row.agents.map(id => id.split('/').pop()), row.members.length], [['checkout-lead'], 2]);
});
