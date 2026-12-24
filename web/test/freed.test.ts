import assert from 'node:assert/strict';
import {test} from 'node:test';
import {dayColumns, size, type Disk} from '../src/freed.ts';

const disk: Disk = {
  since: '2026-01-01T23:00:00Z', total: 3e9, retired: 2e9, swept: 1e9, high: 0,
  cleanups: 2, per_cleanup: 15e8, days: 4, per_day: 75e7,
  by_day: {'2026-01-01': {retired: 2e9, swept: 0}, '2026-01-03': {retired: 0, swept: 1e9}},
};

test('a column for every day up to today, the empty ones too', () => {
  assert.deepEqual(dayColumns(disk, Date.parse('2026-01-04T00:30:00Z')).map(d => [d.day, d.retired + d.swept]),
    [['2026-01-01', 2e9], ['2026-01-02', 0], ['2026-01-03', 1e9], ['2026-01-04', 0]]);
  const late = dayColumns(disk, Date.parse('2026-05-01T00:00:00Z'));
  assert.deepEqual([late.length, late.at(-1)!.day], [60, '2026-05-01']);
  assert.deepEqual(dayColumns({...disk, since: null}), []);
});

test('sizes as the board writes them', () => {
  assert.deepEqual([3.14e9, 218_600_000, 9000].map(size), ['3.1 GB', '219 MB', '9 KB']);
});
