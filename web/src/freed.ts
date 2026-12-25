// The disk space the fleet cleared (#1715), as `GET /disk` answers it, made ready for the card.
type Sum = {bytes: number; cleanups: number; largest: number};
export type Cut = Sum & {
  day: string; host: string; repo: string | null; swept: boolean;
  /** Counted with shared files, so less was really freed (#1895). Absent when exact. */
  high?: boolean;
  /** Of `bytes`, what a `disk.freed` record names a kind for. */
  kinds?: Record<string, Sum>;
  /** Of `bytes`, what no `disk.freed` accounts for. Absent from a hub from before. */
  unrecorded?: number | null;
};
export type Disk = {
  since?: string | null;
  total: number; high: number;
  cleanups: number; per_cleanup: number; days: number; per_day: number;
  /** Absent from a hub from before. */
  cuts?: Cut[];
  by_day?: Record<string, {cleanups?: number; high_cleanups?: number}>;
};

/**
 * `disk` as measured exactly (#1895): the headline, the split, the days and the four numbers are
 * of this, so they add up. `older` is what was left out, all of it before the day `before`.
 */
export function exactOf(disk: Disk): Disk & {older?: {bytes: number; before: string}} {
  const last = (disk.cuts ?? []).filter(c => c.high).map(c => c.day).sort().at(-1);
  if (!disk.since || !last) return disk;
  const cuts = disk.cuts!.filter(c => !c.high);
  const first = cuts.map(c => c.day).sort()[0];
  const byDay = Object.fromEntries(Object.entries(disk.by_day ?? {}).map(([day, d]) => [day, {cleanups: (d.cleanups ?? 0) - (d.high_cleanups ?? 0)}]));
  const total = cuts.reduce((n, c) => n + c.bytes, 0);
  const cleanups = disk.cleanups - Object.values(disk.by_day ?? {}).reduce((n, d) => n + (d.high_cleanups ?? 0), 0);
  const days = first ? disk.days - (Date.parse(first) - Date.parse(disk.since.slice(0, 10))) / DAY_MS : 0;
  return {
    since: first, total, high: disk.high, cuts, by_day: byDay,
    cleanups, per_cleanup: cleanups ? Math.floor(total / cleanups) : 0,
    days, per_day: days ? Math.floor(total / days) : 0,
    older: {bytes: disk.high, before: new Date(Date.parse(last) + DAY_MS).toISOString().slice(0, 10)},
  };
}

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
const NAMED = 7;
const KINDS: Record<string, string> = {
  worktree_files: 'Worktree files', build_output: 'Build output', packages: 'Packages',
  caches: 'Caches', temporary: 'Temporary folders', transcripts: 'Transcripts',
};
/** A column a day: more than this and a phone's columns are thinner than a hair. */
const COLUMNS = 60;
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

/** The bytes with no record of kinds: removed worktrees', and disk sweeps'. */
export function unrecorded(cuts: Cut[]) {
  const of = (swept: boolean) => cuts.filter(c => c.swept === swept)
    .reduce((n, c) => n + (c.unrecorded ?? c.bytes - Object.values(c.kinds ?? {}).reduce((k, s) => k + s.bytes, 0)), 0);
  return {retired: of(false), swept: of(true)};
}

/**
 * A cut's bytes under the names the split gives them. What a record does not say is "Not
 * recorded"; nothing is guessed. By kind, what no `disk.freed` names is a removed worktree, or
 * for a sweep not recorded.
 */
function named(cut: Cut, by: By): [string, Sum][] {
  if (by === 'host') return [[cut.host, cut]];
  if (by === 'repo') return [[cut.repo ?? NOT_RECORDED, cut]];
  const kinds = Object.entries(cut.kinds ?? {});
  const rest = cut.bytes - kinds.reduce((n, [, k]) => n + k.bytes, 0);
  const cleanups = Math.max(1, cut.cleanups - Math.max(0, ...kinds.map(([, k]) => k.cleanups)));
  return [
    // A kind a later hub knows and this page does not keeps its own name.
    ...kinds.map(([kind, sum]): [string, Sum] => [KINDS[kind] ?? kind, sum]),
    ...(rest > 0 ? [[cut.swept ? NOT_RECORDED : 'Removed worktrees', {bytes: rest, cleanups, largest: Math.min(cut.largest, rest)}] as [string, Sum]] : []),
  ];
}

const sum = (groups: Group[], name: string): Group =>
  groups.reduce((all, g) => {
    for (const [day, bytes] of Object.entries(g.days)) all.days[day] = (all.days[day] ?? 0) + bytes;
    return {name, bytes: all.bytes + g.bytes, cleanups: all.cleanups + g.cleanups, largest: Math.max(all.largest, g.largest), days: all.days};
  }, {name, bytes: 0, cleanups: 0, largest: 0, days: {} as Record<string, number>});

/** The split's groups, largest first, then `Other` and `Not recorded`. */
export function groupsOf(cuts: Cut[], by: By): Group[] {
  const all = new Map<string, Group>();
  for (const cut of cuts) {
    for (const [name, part] of named(cut, by)) {
      const group = all.get(name) ?? {name, bytes: 0, cleanups: 0, largest: 0, days: {}};
      group.bytes += part.bytes;
      group.cleanups += part.cleanups;
      group.largest = Math.max(group.largest, part.largest);
      group.days[cut.day] = (group.days[cut.day] ?? 0) + part.bytes;
      all.set(name, group);
    }
  }
  const unknown = all.get(NOT_RECORDED);
  all.delete(NOT_RECORDED);
  const sorted = [...all.values()].sort((a, b) => b.bytes - a.bytes);
  const rest = sorted.length > NAMED ? [sum(sorted.splice(NAMED - 1), OTHER)] : [];
  return [...sorted, ...rest, ...(unknown ? [unknown] : [])];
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
      // A cleanup of two repositories is in two cuts; the hub's own count of the day has it once.
      cleanups: disk.by_day?.[day]?.cleanups ?? (disk.cuts ?? []).reduce((n, c) => n + (c.day === day ? c.cleanups : 0), 0),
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
