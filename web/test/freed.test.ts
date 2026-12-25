import assert from 'node:assert/strict';
import {test} from 'node:test';
import {columnsOf, groupFacts, groupsOf, periodOf, share, size, type Cut, type Disk, unrecorded, upTo} from '../src/freed.ts';
import {diskOf, TODAY} from './diskFixture.ts';

const cut = (day: string, repo: string | null, bytes: number, swept = false): Cut =>
  ({day, host: 'studio', repo, swept, bytes, cleanups: 1, largest: bytes});
const cuts = [cut('2026-01-01', 'shop', 20e9), cut('2026-01-03', null, 30e9, true), cut('2026-01-03', 'docs', 5e9)];
const disk: Disk = {since: '2026-01-01T23:00:00Z', total: 55e9, high: 0, cleanups: 3, per_cleanup: 0, days: 4, per_day: 0, cuts};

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

// One day with a cut of each kind: exact and counted with shared files, a retire and a sweep.
const day = '2026-01-03';
const mixed: Disk = {
  since: '2026-01-01T23:00:00Z', total: 40e9, high: 35e9, cleanups: 5, per_cleanup: 8e9, days: 4, per_day: 10e9,
  by_day: {'2026-01-01': {cleanups: 1, high_cleanups: 1}, [day]: {cleanups: 4, high_cleanups: 2}},
  cuts: [
    {...cut('2026-01-01', 'old', 20e9), high: true},
    {...cut(day, 'shop', 10e9), high: true}, {...cut(day, null, 5e9, true), high: true},
    cut(day, 'shop', 3e9), cut(day, null, 2e9, true),
  ],
};
const NOW = Date.parse('2026-01-04T12:00:00Z');

test('a period keeps the two ways of counting apart, and averages the exact one only', () => {
  const all = periodOf(mixed, 'all', NOW);
  assert.deepEqual([all.exact, all.shared, all.total, all.cleanups, all.per_cleanup, all.days, all.per_day],
    [5e9, 35e9, 40e9, 2, 2.5e9, 2, 2.5e9]);
  for (const by of ['repo', 'kind', 'host'] as const) {
    const groups = groupsOf(all.cuts, by);
    assert.equal(groups.reduce((n, g) => n + g.bytes, 0), all.total, by);
    assert.equal(groups.reduce((n, g) => n + g.shared, 0), all.shared, by);
    assert.deepEqual(columnsOf(all, groups, mixed.by_day).map(d => [d.day, d.bytes / 1e9, d.shared / 1e9, d.cleanups]),
      [['2026-01-01', 20, 20, 1], ['2026-01-02', 0, 0, 0], [day, 20, 15, 4], ['2026-01-04', 0, 0, 0]], by);
  }
  const shop = groupsOf(all.cuts, 'repo').find(g => g.name === 'shop')!;
  assert.deepEqual(groupFacts(shop, all.total).map(f => f[1]), ['up to 13.0 GB', '3.0 GB', '33%', '1', '3.0 GB', '3.0 GB', '3 Jan, up to 13.0 GB']);
  assert.equal(upTo(1e9, 0), '1.0 GB');
});

test('the last days of a period, with today', () => {
  const week = periodOf(mixed, '7', Date.parse('2026-01-09T01:00:00Z'));
  assert.deepEqual([week.total / 1e9, week.exact / 1e9, week.cleanups, week.days], [20, 5, 2, 7]);
  assert.deepEqual(columnsOf(week, groupsOf(week.cuts, 'repo')).map(d => d.day), [day, '2026-01-04', '2026-01-05', '2026-01-06', '2026-01-07', '2026-01-08', '2026-01-09']);
  // Nothing in it.
  const later = periodOf(mixed, '7', Date.parse('2026-03-01T00:00:00Z'));
  assert.deepEqual([later.total, later.cleanups, later.per_cleanup, later.days, later.per_day], [0, 0, 0, 7, 0]);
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
  assert.deepEqual([3.14e9, 218_600_000, 9000].map(size), ['3.1 GB', '219 MB', '9 KB']);
  assert.deepEqual([share(1, 1000), share(1, 3)], ['<1%', '33%']);
  assert.deepEqual(groupFacts(groupsOf(cuts, 'repo')[0], 55e9).map(f => f[1]), ['20.0 GB', '36%', '1', '20.0 GB', '20.0 GB', '1 Jan, 20.0 GB']);
});

test('the note counts only what no record of kinds accounts for', () => {
  const full = {...cut('2026-01-01', 'shop', 10e9), unrecorded: 0, kinds: {build_output: {bytes: 9.96e9, cleanups: 1, largest: 9.96e9}}};
  assert.deepEqual(unrecorded([full]), {retired: 0, swept: 0});
  assert.deepEqual(unrecorded([full, {...cut('2026-01-01', null, 3e9, true), unrecorded: 3e9}, cut('2026-01-02', 'docs', 1e9)]), {retired: 1e9, swept: 3e9});
});

test("the README picture's data agrees with itself and records every repository and kind", () => {
  const all = periodOf(diskOf(), 'all', Date.parse(`${TODAY}T18:00:00Z`));
  assert.deepEqual([all.total, all.shared], [diskOf().total, diskOf().high]);
  const sum = (ns: number[]) => ns.reduce((n, m) => n + m, 0);
  for (const by of ['repo', 'kind', 'host'] as const) {
    const groups = groupsOf(all.cuts, by);
    assert.equal(sum(groups.map(g => g.bytes)), all.total);
    assert.ok(!groups.some(g => g.name === 'Not recorded' || g.name === 'Removed worktrees'), by);
    const columns = columnsOf(all, groups, diskOf().by_day);
    assert.deepEqual([columns.length, sum(columns.map(d => d.bytes))], [diskOf().days, all.total]);
  }
  // So the card's note says nothing is without a record.
  assert.deepEqual(unrecorded(all.cuts), {retired: 0, swept: 0});
  // As the pictured rows read them: the rounded shares are 100 too.
  assert.equal(sum(groupsOf(all.cuts, 'repo').map(g => Number.parseInt(share(g.bytes, all.total)))), 100);
});
