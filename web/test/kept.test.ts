import assert from 'node:assert/strict';
import {test} from 'node:test';
import type {Fleet} from '../src/fleet.ts';
import {atCap, byReason, keptItems, total, type Kept} from '../src/kept.ts';
import {keptRecords} from './keptFixture.ts';

const NOW = Date.parse('2026-01-10T12:00:00Z');
const fleet = {state: {agents: {}, worktrees: {}}, worktree_of: {}} as unknown as Fleet;
const record = (path: string, reason: string, hoursAgo = 1, bytes?: number): Kept =>
  ({at: new Date(NOW - hoursAgo * 3_600_000).toISOString(), host: 'studio', path, reason, bytes});

test('a few hundred records shaped like the real ones fall into three lists', () => {
  const items = keptItems(keptRecords(NOW), fleet, NOW);
  const count = (where: string) => items.filter(i => i.where === where).length;
  assert.deepEqual([items.length, count('yours'), count('later'), count('left')], [408, 33, 159, 216]);
  assert.deepEqual(byReason(items.filter(i => i.where === 'later')).map(r => [r.why, r.items.length]).sort((a, b) => Number(b[1]) - Number(a[1])), [
    ['Files git cannot judge, written in the last 24 h', 102], ['An agent is up in it', 26], ['A session is live in it', 12],
    ['A process is using it', 8], ['Not idle long enough', 6], ['Its agent has not been down long enough', 5],
  ]);
  assert.deepEqual(items.map(i => i.bytes ?? 0), items.map(i => i.bytes ?? 0).toSorted((a, b) => b - a));
});

test('one item a path by its newest record; one not written for two days is gone', () => {
  const items = keptItems([record('/a', 'in_use', 30, 5), record('/a', 'dirty', 2, 7), record('/b', 'dirty', 50)], fleet, NOW);
  assert.deepEqual(items.map(i => [i.path, i.where, i.bytes, i.since]), [['/a', 'yours', 7, new Date(NOW - 30 * 3_600_000).toISOString()]]);
});

test('many small loose files are one line, counted and added up over the hosts, with nothing to decide', () => {
  const fleetOf = {state: {agents: {}, worktrees: {'studio:/tmp': {}}}, worktree_of: {}} as unknown as Fleet;
  const items = keptItems([
    record('/tmp', '496_small_files_and_folders_left_loose', 1, 1e8), {...record('/private/tmp', '12_small_files_and_folders_left_loose', 1, 2e6), host: 'mini'},
    record('/tmp/large', 'nothing_marks_it_as_an_agent_s_work', 1, 5e7), record('/tmp/both', 'holds_files_beside_its_clones_and_worktrees', 1, 3e7),
  ], fleetOf, NOW);
  assert.ok(items.every(i => i.where === 'left' && i.look === undefined && i.canDecide === false));
  assert.deepEqual(byReason(items).map(r => [r.why, r.count, r.items.length, r.bytes]), [
    ['Small files and folders left loose in a temp folder', 508, 2, 102e6],
    ['Loose in a temp folder, with no git clone or worktree in it', 1, 1, 5e7],
    ['Other files lie beside its git clones and worktrees', 1, 1, 3e7],
  ]);
  // A count of commits is no count of things.
  assert.equal(keptItems([record('/w', '138_commits_on_no_branch')], fleet, NOW)[0].count, undefined);
});

test('an unmeasured size is unknown, never 0', () => {
  const items = keptItems([record('/a', 'dirty', 1, 0), record('/b', 'dirty', 1), record('/c', 'dirty', 1, 3e9)], fleet, NOW);
  assert.deepEqual(items.map(i => i.bytes), [3e9, undefined, undefined]);
  assert.deepEqual(total(items), {bytes: 3e9, unknown: 2});
});

test('work of an agent that is up is not the operator’s to decide', () => {
  const busy = {state: {agents: {'agent:studio/shop/s-1': {}}, worktrees: {'studio:/w/s-1': {}}}, worktree_of: {'agent:studio/shop/s-1': 'studio:/w/s-1', 'agent:studio/shop/gone': 'studio:/w/s-2'}} as unknown as Fleet;
  const items = keptItems([record('/w/s-1', 'dirty'), record('/w/s-2', 'dirty')], busy, NOW);
  assert.deepEqual(items.map(i => [i.path, i.where, i.look]), [['/w/s-1', 'later', undefined], ['/w/s-2', 'yours', `git -C '/w/s-2' status --short`]]);
});

test('each kind of reason has its command; a reason no rule knows is shown as written', () => {
  const of = (reason: string) => keptItems([record("/w/it's", reason)], fleet, NOW)[0];
  assert.equal(of('unpushed').look, `git -C '/w/it'\\''s' log --oneline --branches --not --remotes`);
  for (const [reason, where] of [['2_commits_on_no_remote_and_no_merged_or_closed_pr', 'yours'], ['remove_failed_in_use', 'left'], ['in_use_leaked_pids_not_stopped', 'left'], ['unproven_its_prs_are_unreadable', 'left'], ['pid_pid_a_process_in_it_is_no_idle_shell', 'later']]) assert.equal(of(reason).where, where, reason);
  assert.deepEqual([of('a_new_reason').where, of('a_new_reason').why], ['left', 'a new reason']);
});

test('what GitHub or a slow check did not answer is not the operator’s to decide', () => {
  for (const [reason, why] of [['unpushed_pr_lookup_failed', 'GitHub could not be asked about its commits'], ['unproven_its_prs_are_unreadable', 'GitHub could not be asked about its commits'], ['skipped_timed_out_after_120s_its_process_group_k', 'The check took too long']]) {
    const [item] = keptItems([record('/w', reason)], fleet, NOW);
    assert.deepEqual([item.where, item.why, item.look], ['left', why, undefined], reason);
  }
});

test('kept since is the first time the hub remembers, and the cap is a host’s own', () => {
  const [item] = keptItems([{...record('/w', 'agent_up'), first: '2026-01-01T00:00:00Z'}], fleet, NOW);
  assert.equal(item.since, '2026-01-01T00:00:00Z');
  const of = (host: string, n: number) => Array.from({length: n}, (_, i) => ({...record(`/${i}`, 'agent_up'), host}));
  assert.equal(atCap([...of('a', 499), ...of('b', 499)]), false);
  assert.equal(atCap(of('a', 500)), true);
});

test('the sweep’s own keeping is on purpose; what it could not do, and a reason no rule knows, is not', () => {
  const of = (reason: string) => keptItems([record('/w', reason)], fleet, NOW)[0].isOnPurpose;
  for (const reason of ['in_use', 'written_in_the_last_4_days', 'nothing_marks_it_as_an_agent_s_work', '496_small_files_and_folders_left_loose']) assert.equal(of(reason), true, reason);
  for (const reason of ['remove_failed_in_use', 'skipped_timed_out_after_120s', 'unproven_its_prs_are_unreadable', 'a_new_reason']) assert.equal(of(reason), false, reason);
});

test('what would be lost is the host’s counts, and never nothing', () => {
  const tree = (counts: object) => ({state: {agents: {}, worktrees: {'studio:/w': {state: counts}}}, worktree_of: {}}) as unknown as Fleet;
  const lost = (reason: string, f: Fleet) => keptItems([record('/w', reason)], f, NOW)[0].lost;
  assert.equal(lost('unpushed', tree({unpushed: 2, dirty: 0})), 'Would be lost: 2 commits nowhere else');
  assert.equal(lost('dirty', tree({unpushed: 1, dirty: 3})), 'Would be lost: 1 commit nowhere else, 3 files not committed');
  assert.equal(lost('dirty', tree({unpushed: 0, dirty: 0})), 'What would be lost is not known: the host’s last report counts nothing');
  // The count the reason stands on reads zero: that part is not known.
  assert.equal(lost('unpushed', tree({unpushed: 0, dirty: 2})), 'Would be lost: 2 files not committed. The rest is not known: the host’s last report counts no commit.');
  assert.equal(lost('dirty', tree({unpushed: 3, dirty: 0})), 'Would be lost: 3 commits nowhere else. The rest is not known: the host’s last report counts no file.');
  assert.equal(lost('has_ignored_files', tree({dirty: 1})), 'Would be lost: 1 file not committed. The rest is not known: ignored files are not counted.');
  assert.equal(lost('dirty', fleet), 'What would be lost is not known: the host does not report this folder');
});
