// What `GET /disk` answers for an invented team with a recipes app: the data of the README's
// picture of the disk card (#1821, `diskPicture.ts`). Every name, date and size here is made up.
import type {Cut, Disk} from '../src/freed.ts';

/** The day the picture is taken on: the last day of the data. */
export const TODAY = '2026-03-22';

const APP = 'recipes-app';
const SERVER = 'recipes-server';
const WEB = 'recipes-web';
const DOCS = 'recipes-docs';

const KINDS = ['worktree_files', 'build_output', 'packages', 'caches', 'temporary', 'transcripts'];

/**
 * One cleanup: its day of March, machine and repository, then its size by kind of `KINDS` in
 * tenths of a GB, so that every sum is exact. A sweep removes no worktree, so its first is 0.
 */
type Cleanup = [day: number, host: 'laptop' | 'server', repo: string, ...tenths: number[]];

const CLEANUPS: Cleanup[] = [
  [2, 'server', SERVER, 6, 71, 18, 0, 4, 1],
  [3, 'laptop', APP, 9, 104, 22, 11, 0, 2],
  [3, 'server', WEB, 4, 23, 31, 0, 0, 0],
  [4, 'server', SERVER, 0, 88, 0, 36, 12, 0],
  [5, 'laptop', APP, 11, 132, 0, 18, 0, 3],
  [5, 'laptop', DOCS, 3, 0, 9, 0, 0, 1],
  [6, 'server', SERVER, 7, 64, 25, 0, 6, 2],
  [6, 'server', APP, 8, 97, 14, 0, 0, 1],
  [9, 'laptop', WEB, 5, 31, 42, 7, 0, 1],
  [9, 'server', SERVER, 0, 119, 33, 41, 15, 0],
  [10, 'laptop', APP, 10, 141, 27, 0, 0, 2],
  [11, 'server', SERVER, 6, 58, 12, 0, 3, 1],
  [11, 'laptop', DOCS, 2, 0, 7, 4, 0, 0],
  [12, 'server', APP, 0, 163, 38, 22, 9, 0],
  [12, 'server', WEB, 4, 19, 26, 0, 0, 1],
  [13, 'laptop', APP, 12, 116, 0, 9, 0, 3],
  [14, 'server', SERVER, 0, 47, 0, 29, 8, 0],
  [16, 'laptop', APP, 9, 98, 19, 0, 0, 2],
  [16, 'server', SERVER, 8, 83, 21, 0, 5, 1],
  [17, 'server', WEB, 0, 36, 44, 17, 0, 0],
  [18, 'laptop', APP, 11, 152, 31, 13, 0, 3],
  [18, 'server', SERVER, 5, 69, 0, 0, 7, 1],
  [19, 'laptop', APP, 0, 124, 0, 46, 11, 0],
  [19, 'laptop', DOCS, 2, 0, 19, 0, 0, 1],
  [20, 'server', SERVER, 7, 92, 29, 0, 4, 2],
  [20, 'server', APP, 8, 79, 16, 0, 0, 1],
  [21, 'laptop', WEB, 4, 27, 35, 0, 0, 1],
  [22, 'server', SERVER, 0, 74, 23, 32, 10, 0],
];

/** Before the first of them: counted with shared files, so in the card's one older line only. */
const OLDER: Cleanup[] = [
  [1, 'server', SERVER, 8, 139, 61, 0, 0, 3],
  [1, 'laptop', APP, 9, 98, 42, 11, 0, 4],
];

const GB_TENTH = 1e8;
const dayOf = (day: number) => `2026-03-${String(day).padStart(2, '0')}`;
const DAY_MS = 86_400_000;

/** The same sums as the hub's (`src/freed.rs`), so that the card's figures agree with each other. */
export function diskOf(cleanups: Cleanup[] = CLEANUPS, older: Cleanup[] = OLDER): Disk {
  const cuts = new Map<string, Cut>();
  const byDay: Record<string, {cleanups: number; high_cleanups: number}> = {};
  for (const [i, [dayNumber, host, repo, ...tenths]] of [...older, ...cleanups].entries()) {
    const high = i < older.length;
    const day = dayOf(dayNumber);
    const swept = tenths[0] === 0;
    const bytes = tenths.reduce((n, t) => n + t, 0) * GB_TENTH;
    const key = [day, host, repo, swept, high].join(' ');
    const cut = cuts.get(key) ?? {day, host, repo, swept, high, bytes: 0, cleanups: 0, largest: 0, kinds: {}, unrecorded: 0};
    const add = (sum: {bytes: number; cleanups: number; largest: number}, more: number) => {
      sum.bytes += more;
      sum.cleanups += 1;
      sum.largest = Math.max(sum.largest, more);
    };
    add(cut, bytes);
    tenths.forEach((t, i) => {
      if (t) add((cut.kinds![KINDS[i]] ??= {bytes: 0, cleanups: 0, largest: 0}), t * GB_TENTH);
    });
    cuts.set(key, cut);
    byDay[day] ??= {cleanups: 0, high_cleanups: 0};
    byDay[day].cleanups += 1;
    byDay[day].high_cleanups += Number(high);
  }
  const first = [...older, ...cleanups][0][0];
  const since = `${dayOf(first)}T09:00:00Z`;
  const high = [...cuts.values()].reduce((n, c) => n + (c.high ? c.bytes : 0), 0);
  const total = [...cuts.values()].reduce((n, c) => n + c.bytes, 0);
  const days = (Date.parse(TODAY) - Date.parse(dayOf(first))) / DAY_MS + 1;
  return {
    since, total, high,
    cleanups: older.length + cleanups.length, per_cleanup: Math.floor(total / (older.length + cleanups.length)),
    days, per_day: Math.floor(total / days),
    by_day: byDay, cuts: [...cuts.values()],
  };
}
