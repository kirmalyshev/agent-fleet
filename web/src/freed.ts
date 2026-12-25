// The disk space the fleet cleared (#1715), as `GET /disk` answers it, made ready for the card.
type Sum = {bytes: number; cleanups: number; largest: number};
export type Cut = Sum & {
  day: string; host: string; repo: string | null; swept: boolean;
  /** Of `bytes`, what a `disk.freed` record names a kind for. */
  kinds?: Record<string, Sum>;
  /** Of `bytes`, what no `disk.freed` accounts for. Absent from a hub from before. */
  unrecorded?: number | null;
};
export type Disk = {
  since?: string | null;
  total: number;
  cleanups: number; per_cleanup: number; days: number; per_day: number;
  /** Absent from a hub from before. */
  cuts?: Cut[];
  by_day?: Record<string, {cleanups?: number}>;
};

/** `GET /disk`: the card shows only `measured` (#2102). The rest takes each size as written. */
export type Told = {
  since?: string | null;
  cleanups: number;
  /** Absent from a hub from before. */
  measured?: Disk;
  /** The cleanups of Macs that nothing measured, by day. */
  mac_cleanups?: Record<string, number>;
};

export type Period = '7' | '30' | 'all';
/** The filter by time (#1995): for everything on the card. */
export const PERIODS: {period: Period; label: string}[] = [
  {period: '7', label: '7 days'},
  {period: '30', label: '30 days'},
  {period: 'all', label: 'All time'},
];

/** The first day of a period, as days since 1970: nothing before `since`. */
const startOf = (since: string, period: Period, today: number) => {
  const first = Math.floor(Date.parse(since.slice(0, 10)) / DAY_MS);
  return period === 'all' ? first : Math.max(first, today - Number(period) + 1);
};

/** One period of the measured `disk`, its last UTC days with today. */
export function periodOf(disk: Disk, period: Period, now = Date.now()) {
  const today = Math.floor(now / DAY_MS);
  const dayOf = (day: string) => Math.floor(Date.parse(day) / DAY_MS);
  const start = startOf(disk.since!, period, today);
  const cuts = (disk.cuts ?? []).filter(c => dayOf(c.day) >= start);
  const total = cuts.reduce((n, c) => n + c.bytes, 0);
  // A cleanup of two repositories is in two cuts; the hub's own count of a day has it once.
  const cleanups = Object.entries(disk.by_day ?? {}).filter(([day]) => dayOf(day) >= start)
    .reduce((n, [, d]) => n + (d.cleanups ?? 0), 0);
  const days = Math.max(0, today - start + 1);
  return {
    start, today, cuts, total, cleanups, days,
    per_cleanup: cleanups ? Math.floor(total / cleanups) : 0,
    per_day: days ? Math.floor(total / days) : 0,
  };
}

/** The cleanups by whether their size is in the measured sum, of all time; `null` when all are. */
export function notCounted(told: Told) {
  const counted = told.measured?.cleanups ?? 0;
  const macs = Object.values(told.mac_cleanups ?? {}).reduce((n, count) => n + count, 0);
  const rest = Math.max(0, told.cleanups - counted - macs);
  if (!told.since || macs + rest === 0) return null;
  const parts = ([
    [counted, 'with a measured size'],
    [macs, 'on a Mac, where sizes cannot be measured yet'],
    [rest, 'not measured exactly'],
  ] as const).filter(([n]) => n > 0).map(([n, said]) => `${n} ${said}`);
  return `${told.cleanups} ${told.cleanups === 1 ? 'cleanup' : 'cleanups'} since ${dayName(told.since.slice(0, 10), false)}: ${parts.join(', ')}. ${counted ? 'Only the first are counted here.' : 'None are counted here.'}`;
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
  bytes: number;
  days: Record<string, number>;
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

/** Whole from 10 GB on: each record in the log is rounded. */
export const size = (bytes: number) =>
  bytes >= 1e9 ? `${(bytes / 1e9).toFixed(bytes >= 1e10 ? 0 : 1)} GB` : bytes >= 1e6 ? `${Math.round(bytes / 1e6)} MB` : `${Math.round(bytes / 1e3)} KB`;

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

const group = (name: string): Group => ({name, bytes: 0, days: {}, cleanups: 0, largest: 0});
const addDays = (to: Record<string, number>, day: string, bytes: number) => { to[day] = (to[day] ?? 0) + bytes; };

const sum = (groups: Group[], name: string): Group =>
  groups.reduce((all, g) => {
    for (const [day, bytes] of Object.entries(g.days)) addDays(all.days, day, bytes);
    all.bytes += g.bytes;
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
      into.cleanups += part.cleanups;
      into.largest = Math.max(into.largest, part.largest);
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
 * are weeks from Monday.
 */
export function columnsOf(span: Span, groups: Group[], byDay: Disk['by_day'] = {}) {
  const weekly = span.today - span.start + 1 > COLUMNS;
  const step = weekly ? 7 : 1;
  const first = weekly ? monday(span.start) : span.start;
  return Array.from({length: Math.max(0, Math.floor((span.today - first) / step) + 1)}, (_, i) => {
    const from = first + i * step;
    const days = Array.from({length: step}, (_, d) => iso(from + d)).filter(day => Date.parse(day) / DAY_MS >= span.start);
    const parts = groups.flatMap((g, group) => {
      const bytes = days.reduce((n, day) => n + (g.days[day] ?? 0), 0);
      return bytes ? [{group, name: g.name, bytes}] : [];
    });
    return {
      day: days[0], weekly, parts,
      bytes: parts.reduce((n, p) => n + p.bytes, 0),
      // A cleanup of two repositories is in two cuts; the hub's own count of the day has it once.
      cleanups: days.reduce((n, day) => n + (byDay[day]?.cleanups ?? span.cuts.reduce((m, c) => m + (c.day === day ? c.cleanups : 0), 0)), 0),
    };
  });
}

export function groupFacts(group: Group, total: number): [string, string][] {
  const [day, bytes] = Object.entries(group.days).sort((a, b) => b[1] - a[1])[0];
  return [
    ['Cleared', size(group.bytes)],
    ['Share', share(group.bytes, total)],
    ['Cleanups', String(group.cleanups)],
    ['Per cleanup', size(group.bytes / Math.max(1, group.cleanups))],
    ['Largest', size(group.largest)],
    ['Best day', `${dayName(day, false)}, ${size(bytes)}`],
  ];
}
