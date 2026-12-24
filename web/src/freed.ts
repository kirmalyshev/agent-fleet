// The disk space the fleet cleared (#1715), as `GET /disk` answers it, made ready for the card.
import type {Fact} from './rest.ts';

export type Disk = {
  since?: string | null;
  total: number; retired: number; swept: number; high: number;
  cleanups: number; per_cleanup: number; days: number; per_day: number;
  by_day: Record<string, {retired: number; swept: number}>;
};

/** A column a day: more than this and a phone's columns are thinner than a hair. */
const COLUMNS = 60;
const DAY_MS = 86_400_000;

export const size = (bytes: number) =>
  bytes >= 1e9 ? `${(bytes / 1e9).toFixed(1)} GB` : bytes >= 1e6 ? `${Math.round(bytes / 1e6)} MB` : `${Math.round(bytes / 1e3)} KB`;

/** A UTC day `YYYY-MM-DD` as a person reads it. */
export const dayName = (day: string) =>
  new Date(`${day}T00:00:00Z`).toLocaleDateString('en-GB', {day: 'numeric', month: 'short', year: 'numeric', timeZone: 'UTC'});

/** Every day from `since` to `now`, the last `COLUMNS` of them: a day with nothing freed is a gap. */
export function dayColumns(disk: Disk, now = Date.now()) {
  if (!disk.since) return [];
  const last = Math.floor(now / DAY_MS);
  const first = Math.max(Math.floor(Date.parse(disk.since) / DAY_MS), last - COLUMNS + 1);
  return Array.from({length: Math.max(0, last - first + 1)}, (_, i) => {
    const day = new Date((first + i) * DAY_MS).toISOString().slice(0, 10);
    const {retired = 0, swept = 0} = disk.by_day[day] ?? {};
    return {day, retired, swept};
  });
}

export function diskFacts(disk: Disk): Fact[] {
  return [
    {label: 'cleanups', value: String(disk.cleanups)},
    {label: 'per cleanup', value: size(disk.per_cleanup)},
    {label: disk.days === 1 ? 'day' : 'days', value: String(disk.days)},
    {label: 'per day', value: size(disk.per_day)},
  ];
}
