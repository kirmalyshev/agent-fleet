import assert from 'node:assert/strict';
import {test} from 'node:test';
import {columnsOf, groupFacts, groupsOf, notCounted, periodOf, share, size, type Cut, type Disk, unrecorded} from '../src/freed.ts';
import {diskOf, TODAY} from './diskFixture.ts';

const cut = (day: string, repo: string | null, bytes: number, swept = false): Cut =>
  ({day, host: 'studio', repo, swept, bytes, cleanups: 1, largest: bytes});
const cuts = [cut('2026-01-01', 'shop', 20e9), cut('2026-01-03', null, 30e9, true), cut('2026-01-03', 'docs', 5e9)];
const disk: Disk = {
  since: '2026-01-01T23:00:00Z', total: 55e9, cleanups: 3, per_cleanup: 0, days: 4, per_day: 0, cuts,
  by_day: {'2026-01-01': {cleanups: 1}, '2026-01-03': {cleanups: 2}},
};

test('groups are largest first, and what no record says is last', () => {
  const names = (by: 'repo' | 'kind' | 'host') => groupsOf(cuts, by).map(g => [g.name, g.bytes / 1e9]);
  assert.deepEqual(names('repo'), [['shop', 20], ['docs', 5], ['Not recorded', 30]]);
  assert.deepEqual(names('kind'), [['Removed worktrees', 25], ['Not recorded', 30]]);
  assert.deepEqual(names('host'), [['studio', 55]]);
});

test('past seven names the smallest are one group', () => {
  const many = 'abcdefghi'.split('').map((repo, i) => cut('2026-01-01', repo, (10 - i) * 1e9));
  assert.deepEqual(groupsOf(many, 'repo').map(g => [g.name, g.bytes / 1e9, g.cleanups]),
    [['a', 10, 1], ['b', 9, 1], ['c', 8, 1], ['d', 7, 1], ['e', 6, 1], ['f', 5, 1], ['Other', 9, 3]]);
});

test('by kind, what a record of the kinds names, and the rest as before', () => {
  const split = {...cut('2026-01-01', 'shop', 10e9), kinds: {build_output: {bytes: 6e9, cleanups: 1, largest: 6e9}, later_kind: {bytes: 1e9, cleanups: 1, largest: 1e9}}};
  assert.deepEqual(groupsOf([split, cut('2026-01-01', null, 2e9, true)], 'kind').map(g => [g.name, g.bytes / 1e9]),
    [['Build output', 6], ['Removed worktrees', 3], ['later_kind', 1], ['Not recorded', 2]]);
  assert.deepEqual(groupsOf([split], 'repo').map(g => [g.name, g.bytes / 1e9]), [['shop', 10]]);
});

test('a period sums its own days, and averages over them', () => {
  const all = periodOf(disk, 'all', Date.parse('2026-01-04T12:00:00Z'));
  assert.deepEqual([all.total, all.cleanups, all.per_cleanup, all.days, all.per_day], [55e9, 3, Math.floor(55e9 / 3), 4, 55e9 / 4]);
  const week = periodOf(disk, '7', Date.parse('2026-01-09T01:00:00Z'));
  assert.deepEqual([week.total, week.cleanups, week.days], [35e9, 2, 7]);
  // Nothing in it.
  const later = periodOf(disk, '7', Date.parse('2026-03-01T00:00:00Z'));
  assert.deepEqual([later.total, later.cleanups, later.per_cleanup, later.days, later.per_day], [0, 0, 0, 7, 0]);
});

test('one line says which cleanups are counted, and there is none when all are', () => {
  const since = '2025-12-08T09:00:00Z';
  const measured = (cleanups: number) => ({...disk, cleanups});
  assert.equal(notCounted({since, cleanups: 431, measured: measured(46), mac_cleanups: {'2026-01-01': 2, '2026-01-08': 10}}),
    '431 cleanups since 8 Dec: 46 with a measured size, 12 on a Mac, where sizes cannot be measured yet, 373 not measured exactly. Only the first are counted here.');
  assert.equal(notCounted({since, cleanups: 1, measured: measured(0)}), '1 cleanup since 8 Dec: 1 not measured exactly. None are counted here.');
  assert.equal(notCounted({since, cleanups: 3, measured: measured(3)}), null);
});

test('a column for every day up to today, the empty ones too, and weeks past sixty days', () => {
  const groups = groupsOf(cuts, 'repo');
  assert.deepEqual(columnsOf(periodOf(disk, 'all', Date.parse('2026-01-04T00:30:00Z')), groups).map(d => [d.day, d.bytes / 1e9, d.cleanups]),
    [['2026-01-01', 20, 1], ['2026-01-02', 0, 0], ['2026-01-03', 35, 2], ['2026-01-04', 0, 0]]);
  const late = columnsOf(periodOf(disk, 'all', Date.parse('2026-05-01T00:00:00Z')), groups);
  // 1 January 2026 is a Thursday: its week is named by the first day the log has.
  assert.deepEqual(late.slice(0, 2).map(d => [d.weekly, d.day, d.bytes / 1e9, d.cleanups]), [[true, '2026-01-01', 55, 3], [true, '2026-01-05', 0, 0]]);
  assert.deepEqual([late.length, late.at(-1)!.day], [18, '2026-04-27']);
});

test('sizes and facts as the board writes them', () => {
  assert.deepEqual([107.3e9, 3.14e9, 218_600_000, 9000].map(size), ['107 GB', '3.1 GB', '219 MB', '9 KB']);
  assert.deepEqual([share(1, 1000), share(1, 3)], ['<1%', '33%']);
  assert.deepEqual(groupFacts(groupsOf(cuts, 'repo')[0], 55e9).map(f => f[1]), ['20 GB', '36%', '1', '20 GB', '20 GB', '1 Jan, 20 GB']);
});

test('the note counts only what no record of kinds accounts for', () => {
  const full = {...cut('2026-01-01', 'shop', 10e9), unrecorded: 0, kinds: {build_output: {bytes: 9.96e9, cleanups: 1, largest: 9.96e9}}};
  assert.deepEqual(unrecorded([full]), {retired: 0, swept: 0});
  assert.deepEqual(unrecorded([full, {...cut('2026-01-01', null, 3e9, true), unrecorded: 3e9}, cut('2026-01-02', 'docs', 1e9)]), {retired: 1e9, swept: 3e9});
});

test("the README picture's data agrees with itself and records every repository and kind", () => {
  const measured = diskOf().measured;
  const all = periodOf(measured, 'all', Date.parse(`${TODAY}T18:00:00Z`));
  assert.equal(all.total, measured.total);
  const sum = (ns: number[]) => ns.reduce((n, m) => n + m, 0);
  for (const by of ['repo', 'kind', 'host'] as const) {
    const groups = groupsOf(all.cuts, by);
    assert.equal(sum(groups.map(g => g.bytes)), all.total);
    assert.ok(!groups.some(g => g.name === 'Not recorded' || g.name === 'Removed worktrees'), by);
    const columns = columnsOf(all, groups, measured.by_day);
    assert.deepEqual([columns.length, sum(columns.map(d => d.bytes))], [measured.days, all.total]);
  }
  // So the card's note says nothing is without a record.
  assert.deepEqual(unrecorded(all.cuts), {retired: 0, swept: 0});
  // As the pictured rows read them: the rounded shares are 100 too.
  assert.equal(sum(groupsOf(all.cuts, 'repo').map(g => Number.parseInt(share(g.bytes, all.total)))), 100);
});
