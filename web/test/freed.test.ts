import assert from 'node:assert/strict';
import {test} from 'node:test';
import {dayColumns, groupFacts, groupsOf, share, size, squaresOf, type Cut, type Disk, unrecorded} from '../src/freed.ts';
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

test('a square is 5 GB, whole rows of 40, and more when there is too much', () => {
  const {unit, cells} = squaresOf(groupsOf(cuts, 'repo'));
  assert.deepEqual([unit, cells.length, cells.slice(0, 12)], [5e9, 40, [0, 0, 0, 0, 1, 2, 2, 2, 2, 2, 2, null]]);
  assert.equal(squaresOf(groupsOf([cut('2026-01-01', 'a', 9e12)], 'repo')).unit, 40e9);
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
  const picture = diskOf();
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
