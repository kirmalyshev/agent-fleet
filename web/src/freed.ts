// The disk space the fleet cleared (#1715), as `GET /disk` answers it, made ready for the card.
export type Cut = {
  day: string; host: string; repo: string | null; swept: boolean;
  bytes: number; cleanups: number; largest: number;
};
export type Disk = {
  since?: string | null;
  total: number; high: number;
  cleanups: number; per_cleanup: number; days: number; per_day: number;
  /** Absent from a hub from before. */
  cuts?: Cut[];
};

export type By = 'repo' | 'kind' | 'host';
/** `short` for a phone, where three long labels do not fit. */
export const SPLITS: {by: By; label: string; short: string}[] = [
  {by: 'repo', label: 'Repository', short: 'Repo'},
  {by: 'kind', label: 'Kind of data', short: 'Kind'},
  {by: 'host', label: 'Machine', short: 'Machine'},
];
export const NOT_RECORDED = 'Not recorded';
export const OTHER = 'Other';

export type Group = {name: string; bytes: number; cleanups: number; largest: number; days: Record<string, number>};

/** A colour a group: more than this and the rest are one. */
const NAMED = 5;
/** A column a day: more than this and a phone's columns are thinner than a hair. */
const COLUMNS = 60;
const SQUARE = 5e9;
/** More squares than this and each one stands for more. */
const SQUARES = 400;
const DAY_MS = 86_400_000;

export const size = (bytes: number) =>
  bytes >= 1e9 ? `${(bytes / 1e9).toFixed(1)} GB` : bytes >= 1e6 ? `${Math.round(bytes / 1e6)} MB` : `${Math.round(bytes / 1e3)} KB`;

export const share = (bytes: number, total: number) => {
  const percent = (100 * bytes) / total;
  return percent < 1 ? '<1%' : `${Math.round(percent)}%`;
};

/** A UTC day `YYYY-MM-DD` as a person reads it. */
export const dayName = (day: string, year = true) =>
  new Date(`${day}T00:00:00Z`).toLocaleDateString('en-GB', {day: 'numeric', month: 'short', year: year ? 'numeric' : undefined, timeZone: 'UTC'});

/** What a record does not say is "Not recorded"; nothing is guessed. */
const named = (cut: Cut, by: By) =>
  by === 'host' ? cut.host
  : by === 'kind' ? (cut.swept ? NOT_RECORDED : 'Removed worktrees')
  : cut.repo ?? NOT_RECORDED;

const sum = (groups: Group[], name: string): Group =>
  groups.reduce((all, g) => {
    for (const [day, bytes] of Object.entries(g.days)) all.days[day] = (all.days[day] ?? 0) + bytes;
    return {name, bytes: all.bytes + g.bytes, cleanups: all.cleanups + g.cleanups, largest: Math.max(all.largest, g.largest), days: all.days};
  }, {name, bytes: 0, cleanups: 0, largest: 0, days: {} as Record<string, number>});

/** The split's groups, largest first, then `Other` and `Not recorded`. */
export function groupsOf(cuts: Cut[], by: By): Group[] {
  const all = new Map<string, Group>();
  for (const cut of cuts) {
    const name = named(cut, by);
    const group = all.get(name) ?? {name, bytes: 0, cleanups: 0, largest: 0, days: {}};
    group.bytes += cut.bytes;
    group.cleanups += cut.cleanups;
    group.largest = Math.max(group.largest, cut.largest);
    group.days[cut.day] = (group.days[cut.day] ?? 0) + cut.bytes;
    all.set(name, group);
  }
  const unknown = all.get(NOT_RECORDED);
  all.delete(NOT_RECORDED);
  const sorted = [...all.values()].sort((a, b) => b.bytes - a.bytes);
  const rest = sorted.length > NAMED ? [sum(sorted.splice(NAMED - 1), OTHER)] : [];
  return [...sorted, ...rest, ...(unknown ? [unknown] : [])];
}

/** Whole rows of 40, each square the group that holds its middle; `null` past the end. */
export function squaresOf(groups: Group[]) {
  const total = groups.reduce((n, g) => n + g.bytes, 0);
  let unit = SQUARE;
  while (total / unit > SQUARES) unit *= 2;
  const cells: (number | null)[] = [];
  let group = 0;
  let end = groups[0]?.bytes ?? 0;
  for (let i = 0; i < Math.ceil(total / unit / 40) * 40; i++) {
    const middle = (i + 0.5) * unit;
    while (group < groups.length && middle > end) end += groups[++group]?.bytes ?? 0;
    cells.push(group < groups.length ? group : null);
  }
  return {unit, cells};
}

/** Every day from `since` to `now`, the last `COLUMNS` of them: a day with nothing freed is a gap. */
export function dayColumns(disk: Disk, groups: Group[], now = Date.now()) {
  if (!disk.since) return [];
  const last = Math.floor(now / DAY_MS);
  const first = Math.max(Math.floor(Date.parse(disk.since) / DAY_MS), last - COLUMNS + 1);
  return Array.from({length: Math.max(0, last - first + 1)}, (_, i) => {
    const day = new Date((first + i) * DAY_MS).toISOString().slice(0, 10);
    const parts = groups.flatMap((g, group) => (g.days[day] ? [{group, name: g.name, bytes: g.days[day]}] : []));
    return {
      day, parts,
      bytes: parts.reduce((n, p) => n + p.bytes, 0),
      cleanups: (disk.cuts ?? []).reduce((n, c) => n + (c.day === day ? c.cleanups : 0), 0),
    };
  });
}

export function groupFacts(group: Group, total: number): [string, string][] {
  const [day, bytes] = Object.entries(group.days).sort((a, b) => b[1] - a[1])[0];
  return [
    ['Cleared', size(group.bytes)],
    ['Share', share(group.bytes, total)],
    ['Cleanups', String(group.cleanups)],
    ['Per cleanup', size(group.bytes / group.cleanups)],
    ['Largest', size(group.largest)],
    ['Best day', `${dayName(day, false)}, ${size(bytes)}`],
  ];
}
