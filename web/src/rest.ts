// What Resources, Flow, Doorbells and Hosts show. Ported from `resourcesTab`,
// `flowTab`, `doorbellsTab` and `hostsTab`.
import {matches} from './findings.ts';
import {mb, plural, type Fleet} from './fleet.ts';

export type Holder = {scope?: string | null; pid: number; cwd?: string | null; since: string};
export type Resource = {holder?: Holder | null; waiting?: Holder[]};
export type Limit = {max: number; resources: string[]; until?: string | null};
export type Quota = {
  plan?: string | null; kind?: string; exhausted?: boolean; read_at: string;
  windows: {name: string; used_pct: number; resets_at?: string | null}[];
};
export type Mail = {
  from: string; to: string; kind: string; ref?: string | null; text: string; since: string;
  mail: {state: string; at?: string; rings?: number};
};
export type Host = {
  /** Why no agent can start there, when its multiplexer is not reached. */
  mux_down?: string | null;
  agents: number; ts: string; disk_total: number; disk_free: number;
  machine?: {cores: number; load1: number; load5: number; load15: number; memory_used: number; memory_total: number; power?: {on_battery: boolean; percent: number} | null} | null;
  disk?: {breakdown?: {path: string; bytes: number}[]} | null;
  /** The agent programs it knows; absent for a host that sent no list. */
  programs?: {kind: string; source: string}[];
};
type Percentiles = {p50?: number | null; p90?: number | null};
export type LostTell = {id: string; from: string; to: string; kind: string; text: string; since: string; why: string};
/** One failure behind a host's counter; `recovered_at`: a later try ended well. */
export type HostError = {at: string; kind: string; subject: string; text: string; recovered_at?: string | null};
export type HostCounts = {uptime_s: number; max_rss_kb: number; rings: number; ring_failures: number; herdr_errors: number; write_failures?: number; spooled: number; recent?: HostError[]};
export type Stats = {
  log?: {
    doorbells?: {sent: number; delivered: number; read_unrung: number; pending: number; lost: number; closed?: number; lost_tells?: LostTell[]; retried: number; total_ms: Percentiles; react_ms: Percentiles};
    hosts?: Record<string, {last?: HostCounts | null}>;
  };
  hub?: {uptime_s: number; max_rss_kb: number; events: number; followers: number; post_us: {p50: number}; /** The machine's `[tells] quiet_to_leads` is on. */ quiet_to_leads?: boolean};
};
type Lead = {n: number; p50?: number | null; p90?: number | null};
/** A PR that waits, as `src/flow.rs` sends it. A hub from before sends no title, author or reviewer. */
export type Waiting = {pr: number; state: string; age_s: number; why?: string | null; title?: string | null; author?: string | null; reviewer?: string | null};
export type Flow = Record<string, {
  lead_min: Lead; lead_released_min?: Lead; lead_kept_min?: Lead; fix_rounds: number; idle_seat_s: number;
  waiting: Waiting[];
  /** Missing from a hub from before. */
  to_merge?: Waiting[];
}>;

export type Rest = Fleet & {
  state: Fleet['state'] & {
    resources: Record<string, Resource>;
    limits?: Record<string, Limit>;
    quotas?: Record<string, Quota>;
    mail: Record<string, Mail>;
    hosts: Record<string, Host>;
  };
};

export const dur = (ms: number | null | undefined) =>
  ms == null ? '–'
  : ms < 1000 ? `${ms} ms`
  : ms < 60000 ? `${(ms / 1000).toFixed(1)} s`
  : `${Math.floor(ms / 60000)}m ${String(Math.round(ms / 1000) % 60).padStart(2, '0')}s`;

export function resourceRows({state, under = {}, heavy}: Rest, filter: string, keep?: string | null) {
  const resources = Object.entries(state.resources)
    // The heavy queue has a part of its own.
    .filter(([key]) => !heavy || !key.endsWith(':heavy'))
    .map(([key, r]) => ({key, holder: r.holder, waiting: r.waiting ?? []}))
    .filter(r => r.key === keep || matches(filter, r.key, r.holder?.scope, r.holder?.cwd, ...r.waiting.map(w => w.scope), ...[r.holder, ...r.waiting].map(h => under[h?.scope ?? ''])));
  const limits = Object.entries(state.limits ?? {}).map(([key, limit]) => ({key, ...limit}));
  const quotas = Object.entries(state.quotas ?? {})
    .filter(([key, q]) => matches(filter, key, q.plan, q.kind))
    .map(([key, quota]) => ({key, ...quota}));
  return {resources, limits, quotas};
}

/** Doorbells still to be rung (`sent`) and rung but unread (`delivered`), the longest wait first. */
export function doorbellRows({state}: Rest, filter: string) {
  const all = Object.entries(state.mail).map(([key, m]) => ({key, ...m})).filter(m => matches(filter, m.from, m.to, m.kind, m.text));
  const at = (ts?: string) => Date.parse(ts ?? '');
  return {
    undelivered: all.filter(m => m.mail.state === 'sent').sort((a, b) => at(a.since) - at(b.since)),
    unread: all.filter(m => m.mail.state === 'delivered').sort((a, b) => at(a.mail.at) - at(b.mail.at)),
  };
}

/** The tells `stats` counts as lost, the oldest first. */
export function lostRows(stats: Stats | null, filter: string) {
  return (stats?.log?.doorbells?.lost_tells ?? []).map(t => ({key: t.id, ...t})).filter(t => matches(filter, t.from, t.to, t.kind, t.text, t.why));
}

export type Fact = {label: string; value: string; standsOut?: 'red' | 'orange'; href?: string};

/** A span of minutes, as a person says it. */
const span = (min: number) => (min < 60 ? `${Math.round(min)} min` : min < 2880 ? `${+(min / 60).toFixed(1)} h` : `${Math.round(min / 1440)} days`);
const spread = (half: string, most: string) => `half within ${half}, nine of ten within ${most}`;

export function doorbellFacts(stats: Stats | null): Fact[] {
  const d = stats?.log?.doorbells;
  if (!d) return [];
  return [
    {label: 'sent, last 24 h', value: `${d.sent}`},
    {label: 'delivered', value: `${d.delivered}`},
    {label: 'read before a reminder', value: `${d.read_unrung}`},
    {label: 'waiting now', value: `${d.pending}`},
    {label: 'lost, undelivered > 10 min', value: `${d.lost}`, standsOut: d.lost > 0 ? 'red' : undefined},
    ...(d.closed == null ? [] : [{label: 'recipient closed', value: `${d.closed}`}]),
    {label: 'time until an agent starts on a message, busy ones too', value: d.total_ms.p50 == null ? '–' : spread(dur(d.total_ms.p50), dur(d.total_ms.p90))},
    {label: 'time from a reminder until it starts, half within', value: dur(d.react_ms.p50)},
    {label: 'reminded more than once', value: `${d.retried}`},
  ];
}

/** "Up for 1 day". */
const upFor = (s: number) => {
  const of = (n: number, unit: string) => `Up for ${n} ${unit}${n === 1 ? '' : 's'}`;
  return s >= 86_400 ? of(Math.floor(s / 86_400), 'day') : s >= 3600 ? of(Math.floor(s / 3600), 'hour') : of(Math.floor(s / 60), 'minute');
};

export function hubFacts(stats: Stats | null): Fact[] {
  const hub = stats?.hub;
  if (!hub) return [];
  return [
    {label: 'hub', value: upFor(hub.uptime_s)},
    {label: 'hub memory', value: mb(hub.max_rss_kb)},
    {label: 'write, median', value: dur(Math.round(hub.post_us.p50 / 1000))},
  ];
}

/** Numbers nobody acts on: behind "Details". */
export const hubDetails = (stats: Stats | null): Fact[] =>
  stats?.hub ? [{label: 'events in the log', value: `${stats.hub.events}`}, {label: 'followers', value: `${stats.hub.followers}`}] : [];

/** `Waiting.state` of `src/flow.rs`, in words. */
export const STATE_WORDS: Record<string, string> = {Ready: 'Ready', InReview: 'In review', Approved: 'Approved'};

/** The two numbers that open a list of their PRs, by the word their address has. */
export const LISTS = {
  review: {field: 'waiting', label: 'PRs waiting for review', summary: 'Open, not a draft, and no verdict or review at the newest READY.', none: 'No PR waits for a review.', who: 'reviewer'},
  merge: {field: 'to_merge', label: 'PRs waiting for merge', summary: 'Approved at the newest READY and not merged.', none: 'No PR waits for its merge.', who: 'approved by'},
} as const;
export type ListKind = keyof typeof LISTS;

export function flowFacts(name: string, f: Flow[string]): Fact[] {
  const {n, p50, p90} = f.lead_min;
  return [
    {label: `from ready to merged, last 7 days (${plural(n, 'merge')})`, value: n ? spread(span(p50!), span(p90!)) : '–'},
    {label: 'rounds of fixes', value: `${f.fix_rounds}`},
    ...(['released', 'kept'] as const).flatMap(k => {
      const d = f[`lead_${k}_min`];
      return d?.n ? [{label: `where the author was ${k === 'kept' ? 'kept' : 'let go'} (${plural(d.n, 'merge')})`, value: `half within ${span(d.p50!)}`}] : [];
    }),
    ...(Object.keys(LISTS) as ListKind[]).flatMap(kind => {
      const rows = f[LISTS[kind].field];
      const standsOut = kind === 'review' && rows?.length ? ('orange' as const) : undefined;
      return rows ? [{label: LISTS[kind].label, value: `${rows.length}`, standsOut, href: `#flow/${kind}/${name}`}] : [];
    }),
    {label: 'hours agents stood idle today', value: `${(f.idle_seat_s / 3600).toFixed(1)} h`},
  ];
}

/** What the reader can do about a failure. */
export function toDo({kind, recovered_at}: HostError) {
  if (recovered_at) return 'Nothing to do.';
  if (kind === 'ring') return 'Open the agent’s pane: a dialog or a hung program stops a doorbell.';
  if (kind === 'herdr') return 'If it goes on, check that herdr runs on that machine.';
  return 'Read the host’s log: that event is not in the hub’s record.';
}

/** A report this old stands out: a host sends one every minute. */
const LATE_MS = 180_000;

const SOURCES: Record<string, string> = {'built-in': 'built in', shipped: 'shipped with the fleet', local: 'added on this machine'};

/** A machine's agent programs by where they came from, on one line; '' when it sent no list. */
export function programsLine(programs: Host['programs'] = []) {
  const order = [...new Set([...Object.keys(SOURCES), ...programs.map(p => p.source)])];
  return order.flatMap(source => {
    const kinds = programs.filter(p => p.source === source).map(p => p.kind);
    return kinds.length ? [`${SOURCES[source] ?? source}: ${kinds.join(', ')}`] : [];
  }).join(' · ');
}
const gb = (bytes: number) => (bytes / 1e9).toFixed(1);

export function hostRows({state}: Rest, stats: Stats | null, filter: string, now = Date.now()) {
  return Object.entries(state.hosts)
    .filter(([name]) => matches(filter, name))
    .map(([name, host]) => {
      const m = host.machine;
      const last = stats?.log?.hosts?.[name]?.last;
      const recent = [...(last?.recent ?? [])].reverse();
      // Only what has not ended well since is wrong now; a count alone never says that.
      const isWrong = (kind: string) => recent.some(e => e.kind === kind && !e.recovered_at);
      return {
        key: name, agents: host.agents, ts: host.ts,
        cannotStart: host.mux_down,
        programs: programsLine(host.programs),
        load: m ? `${m.load1.toFixed(1)} / ${m.load5.toFixed(1)} / ${m.load15.toFixed(1)} · ${m.cores}c` : '',
        isLoaded: !!m && m.cores > 0 && m.load5 > 2 * m.cores,
        memory: m ? `${gb(m.memory_used)} of ${gb(m.memory_total)} GB` : '',
        battery: m?.power?.on_battery ? `on battery at ${m.power.percent}%` : '',
        disk: `${gb(host.disk_free)} of ${gb(host.disk_total)} GB`,
        isFull: host.disk_total > 0 && host.disk_free < 5e9,
        largest: (host.disk?.breakdown ?? []).slice().sort((a, b) => b.bytes - a.bytes).slice(0, 3).map(e => `${e.path} ${gb(e.bytes)} GB`).join(' · '),
        isLate: now - Date.parse(host.ts) > LATE_MS,
        up: last ? dur(last.uptime_s * 1000) : '',
        ownMemory: last ? mb(last.max_rss_kb) : '',
        rings: last?.rings,
        ringFailures: last?.ring_failures,
        herdrErrors: last?.herdr_errors,
        spooled: last?.spooled,
        writeFailures: last?.write_failures,
        recent,
        isRingWrong: isWrong('ring'),
        isHerdrWrong: isWrong('herdr'),
        isWriteWrong: isWrong('write'),
      };
    });
}
