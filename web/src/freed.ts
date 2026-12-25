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

export type Period = '7' | '30' | 'all';
/** The filter by time (#1995): for everything on the card. */
export const PERIODS: {period: Period; label: string}[] = [
  {period: '7', label: '7 days'},
  {period: '30', label: '30 days'},
  {period: 'all', label: 'All time'},
];

/**
 * One period of `disk`, its last UTC days with today, the two ways of counting apart (#1995).
 * `exact` was measured exactly and `shared` counts files a package cache shares, so less was
 * really freed. The averages are of the exact part only, over its cleanups and its days.
 */
export function periodOf(disk: Disk, period: Period, now = Date.now()) {
  const today = Math.floor(now / DAY_MS);
  const dayOf = (day: string) => Math.floor(Date.parse(day) / DAY_MS);
  const all = disk.cuts ?? [];
  const start = period === 'all' ? dayOf(disk.since!.slice(0, 10)) : Math.max(dayOf(disk.since!.slice(0, 10)), today - Number(period) + 1);
  const cuts = all.filter(c => dayOf(c.day) >= start);
  const of = (high: boolean) => cuts.filter(c => !!c.high === high).reduce((n, c) => n + c.bytes, 0);
  const exact = of(false);
  const shared = of(true);
  // A cleanup of two repositories is in two cuts; the hub's own count of a day has it once.
  const counted = Object.entries(disk.by_day ?? {}).filter(([day]) => dayOf(day) >= start);
  const cleanups = counted.length && counted.every(([, d]) => d.cleanups !== undefined)
    ? counted.reduce((n, [, d]) => n + d.cleanups! - (d.high_cleanups ?? 0), 0)
    : period === 'all' ? disk.cleanups : cuts.reduce((n, c) => n + (c.high ? 0 : c.cleanups), 0);
  const first = all.filter(c => !c.high).map(c => dayOf(c.day)).sort((a, b) => a - b)[0];
  const days = first === undefined ? 0 : Math.max(0, today - Math.max(first, start) + 1);
  return {
    start, today, cuts, exact, shared, total: exact + shared, cleanups, days,
    per_cleanup: cleanups ? Math.floor(exact / cleanups) : 0,
    per_day: days ? Math.floor(exact / days) : 0,
  };
}
export type Span = ReturnType<typeof periodOf>;

export type By = 'repo' | 'kind' | 'host';
/** `short` for a phone, where three long labels do not fit. */
export const SPLITS: {by: By; label: string; short: string}[] = [
  {by: 'repo', label: 'Repository', short: 'Repo'},
  {by: 'kind', label: 'Kind of data', short: 'Kind'},
  {by: 'host', label: 'Machine', short: 'Machine'},
];
export const NOT_RECORDED = 'Not recorded';
export const OTHER = 'Other';

export type Group = {
  name: string;
  /** Of both ways of counting. */
  bytes: number;
  days: Record<string, number>;
  /** Of `bytes` and of `days`, what was counted with shared files. */
  shared: number;
  sharedDays: Record<string, number>;
  /** Of the exact part only, as every average is. */
  cleanups: number; largest: number;
};

/** A colour a group: more than this and the rest are one. */
const NAMED = 7;
const KINDS: Record<string, string> = {
  worktree_files: 'Worktree files', build_output: 'Build output', packages: 'Packages',
  caches: 'Caches', temporary: 'Temporary folders', transcripts: 'Transcripts',
};
/** A column a day: more than this and a phone's columns are thinner than a hair, so weeks. */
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

const group = (name: string): Group => ({name, bytes: 0, days: {}, shared: 0, sharedDays: {}, cleanups: 0, largest: 0});
const addDays = (to: Record<string, number>, day: string, bytes: number) => { to[day] = (to[day] ?? 0) + bytes; };

const sum = (groups: Group[], name: string): Group =>
  groups.reduce((all, g) => {
    for (const [day, bytes] of Object.entries(g.days)) addDays(all.days, day, bytes);
    for (const [day, bytes] of Object.entries(g.sharedDays)) addDays(all.sharedDays, day, bytes);
    all.bytes += g.bytes;
    all.shared += g.shared;
    all.cleanups += g.cleanups;
    all.largest = Math.max(all.largest, g.largest);
    return all;
  }, group(name));

/** The split's groups, largest first, then `Other` and `Not recorded`. */
export function groupsOf(cuts: Cut[], by: By): Group[] {
  const all = new Map<string, Group>();
  for (const cut of cuts) {
    for (const [name, part] of named(cut, by)) {
      const into = all.get(name) ?? group(name);
      into.bytes += part.bytes;
      addDays(into.days, cut.day, part.bytes);
      if (cut.high) {
        into.shared += part.bytes;
        addDays(into.sharedDays, cut.day, part.bytes);
      } else {
        into.cleanups += part.cleanups;
        into.largest = Math.max(into.largest, part.largest);
      }
      all.set(name, into);
    }
  }
  const unknown = all.get(NOT_RECORDED);
  all.delete(NOT_RECORDED);
  const sorted = [...all.values()].sort((a, b) => b.bytes - a.bytes);
  const rest = sorted.length > NAMED ? [sum(sorted.splice(NAMED - 1), OTHER)] : [];
  return [...sorted, ...rest, ...(unknown ? [unknown] : [])];
}

/** The Monday of the week of the day, both as days since 1970. */
const monday = (day: number) => day - ((day + 3) % 7);
const iso = (day: number) => new Date(day * DAY_MS).toISOString().slice(0, 10);

/**
 * The period's columns: every day of it, one with nothing freed a gap. More than `COLUMNS` days
 * are weeks from Monday. A part is a group's bytes of one way of counting, the exact ones first.
 */
export function columnsOf(span: Span, groups: Group[], byDay: Disk['by_day'] = {}) {
  const weekly = span.today - span.start + 1 > COLUMNS;
  const step = weekly ? 7 : 1;
  const first = weekly ? monday(span.start) : span.start;
  return Array.from({length: Math.max(0, Math.floor((span.today - first) / step) + 1)}, (_, i) => {
    const from = first + i * step;
    const days = Array.from({length: step}, (_, d) => iso(from + d)).filter(day => Date.parse(day) / DAY_MS >= span.start);
    const parts = [false, true].flatMap(shared => groups.flatMap((g, group) => {
      const bytes = days.reduce((n, day) => n + (shared ? g.sharedDays[day] ?? 0 : (g.days[day] ?? 0) - (g.sharedDays[day] ?? 0)), 0);
      return bytes ? [{group, name: g.name, bytes, shared}] : [];
    }));
    return {
      day: days[0], weekly, parts,
      bytes: parts.reduce((n, p) => n + p.bytes, 0),
      shared: parts.reduce((n, p) => n + (p.shared ? p.bytes : 0), 0),
      // A cleanup of two repositories is in two cuts; the hub's own count of the day has it once.
      cleanups: days.reduce((n, day) => n + (byDay[day]?.cleanups ?? span.cuts.reduce((m, c) => m + (c.day === day ? c.cleanups : 0), 0)), 0),
    };
  });
}

/** A sum of both ways of counting never passes for a measured one (#1995). */
export const upTo = (bytes: number, shared: number) => (shared > 0 ? `up to ${size(bytes)}` : size(bytes));

export function groupFacts(group: Group, total: number): [string, string][] {
  const [day, bytes] = Object.entries(group.days).sort((a, b) => b[1] - a[1])[0];
  const exact = group.bytes - group.shared;
  return [
    ['Cleared', upTo(group.bytes, group.shared)],
    ...(group.shared ? [['Of it exact', exact ? size(exact) : 'none'] as [string, string]] : []),
    ['Share', share(group.bytes, total)],
    ...(group.cleanups ? [
      ['Cleanups, exact', String(group.cleanups)],
      ['Per cleanup, exact', size(exact / group.cleanups)],
      ['Largest, exact', size(group.largest)],
    ] as [string, string][] : []),
    ['Best day', `${dayName(day, false)}, ${upTo(bytes, group.sharedDays[day] ?? 0)}`],
  ];
}
