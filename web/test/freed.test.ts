import assert from 'node:assert/strict';
import {test} from 'node:test';
import {dayColumns, exactOf, groupFacts, groupsOf, share, size, type Cut, type Disk, unrecorded} from '../src/freed.ts';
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
test('what was counted with shared files is left out of the total, the split and the days alike', () => {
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
  const exact = exactOf(mixed);
  assert.deepEqual([exact.since, exact.total, exact.cleanups, exact.per_cleanup, exact.days, exact.per_day],
    [day, 5e9, 2, 2.5e9, 2, 2.5e9]);
  assert.deepEqual(exact.older, {bytes: 35e9, before: '2026-01-04'});
  assert.equal(exact.total, mixed.total - mixed.high);
  for (const by of ['repo', 'kind', 'host'] as const) {
    const groups = groupsOf(exact.cuts!, by);
    const columns = dayColumns(exact, groups, Date.parse('2026-01-04T12:00:00Z'));
    assert.equal(groups.reduce((n, g) => n + g.bytes, 0), exact.total, by);
    assert.deepEqual(columns.map(d => [d.day, d.bytes / 1e9, d.cleanups]), [[day, 5, 2], ['2026-01-04', 0, 0]], by);
  }
  // Nothing to leave out: the hub's answer as it is.
  assert.equal(exactOf(disk), disk);
});

test('a column for every day up to today, the empty ones too', () => {
  const groups = groupsOf(cuts, 'repo');
  assert.deepEqual(dayColumns(disk, groups, Date.parse('2026-01-04T00:30:00Z')).map(d => [d.day, d.bytes / 1e9, d.cleanups]),
    [['2026-01-01', 20, 1], ['2026-01-02', 0, 0], ['2026-01-03', 35, 2], ['2026-01-04', 0, 0]]);
  const late = dayColumns(disk, groups, Date.parse('2026-05-01T00:00:00Z'));
  assert.deepEqual([late.length, late.at(-1)!.day], [60, '2026-05-01']);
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
  // What the card shows of it: the older, shared-counted part is left out.
  const picture = exactOf(diskOf());
  assert.equal(picture.total, diskOf().total - diskOf().high);
  assert.equal(picture.older!.before, '2026-03-02');
  const sum = (ns: number[]) => ns.reduce((n, m) => n + m, 0);
  for (const by of ['repo', 'kind', 'host'] as const) {
    const groups = groupsOf(picture.cuts!, by);
    assert.equal(sum(groups.map(g => g.bytes)), picture.total);
    assert.ok(!groups.some(g => g.name === 'Not recorded' || g.name === 'Removed worktrees'), by);
    const columns = dayColumns(picture, groups, Date.parse(`${TODAY}T18:00:00Z`));
    assert.deepEqual([columns.length, sum(columns.map(d => d.bytes)), sum(columns.map(d => d.cleanups))], [picture.days, picture.total, picture.cleanups]);
  }
  // So the card's note says nothing is without a record.
  assert.deepEqual(unrecorded(picture.cuts!), {retired: 0, swept: 0});
  // As the pictured rows read them: the rounded shares are 100 too.
  assert.equal(sum(groupsOf(picture.cuts!, 'repo').map(g => Number.parseInt(share(g.bytes, picture.total)))), 100);
});
