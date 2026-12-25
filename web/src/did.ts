// What the fleet did (#2008), as `GET /did` answers it, made ready for the card on the Stats tab.
import type {Period} from './freed.ts';
import {shortName} from './panes.ts';

export type Did = {
  today: string;
  since: {merges?: string | null; reviews?: string | null; asked_operator?: string | null; asked_leads?: string | null; waiting?: string | null};
  prs: {repo: string; pr: number; merged: string | null; ready_min: number | null; reviewed: string | null; sent_back: boolean}[];
  questions: {day: string; lead: string | null; n: number}[];
  /** Absent from a hub from before. */
  waits?: {day: string; on: 'operator' | 'ci' | 'lead' | 'unknown'; lead: boolean; seconds: number}[];
  /** What became of the operator's questions, by the day each closed. Absent from a hub from before. */
  answers?: {open: number; days: {day: string; answered: number; back: number}[]};
};

export const DID_DAYS = 60;
const DAY_MS = 86_400_000;
/** Named apart in the chart and the leads' rows; the rest are one. */
const NAMED = 5;
export const OTHERS = 'Others';

const dayOf = (day: string) => Math.floor(Date.parse(day) / DAY_MS);
const iso = (day: number) => new Date(day * DAY_MS).toISOString().slice(0, 10);
/** The Monday of the week of the day, both as days since 1970. */
const monday = (day: number) => day - ((day + 3) % 7);

/** The most of `counted` by name, largest first, the small ones together. */
function ranked(counted: Map<string, number>) {
  // The hub's own `Others` is one row with the small ones here, and last.
  const all = [...counted].filter(([name]) => name !== OTHERS).map(([name, n]) => ({name, n})).sort((a, b) => b.n - a.n || a.name.localeCompare(b.name));
  const named = all.length <= NAMED + 1 ? all : all.slice(0, NAMED);
  const rest = all.slice(named.length).reduce((n, r) => n + r.n, counted.get(OTHERS) ?? 0);
  return rest ? [...named, {name: OTHERS, n: rest}] : named;
}
const add = (to: Map<string, number>, key: string, n: number) => to.set(key, (to.get(key) ?? 0) + n);

/** The value `q` of the way up the sorted `values`, as `stats` takes it. */
const at = (values: number[], q: number) => (values.length ? values[Math.round((values.length - 1) * q)] : null);

export function didOf(did: Did, period: Period) {
  const today = dayOf(did.today);
  const start = period === 'all' ? -Infinity : today - Number(period) + 1;
  const within = (day: string | null | undefined) => !!day && dayOf(day) >= start;

  const merged = did.prs.filter(p => within(p.merged));
  const repos = ranked(merged.reduce((m, p) => add(m, shortName(p.repo), 1), new Map<string, number>()));
  const named = new Set(repos.map(r => r.name));

  const first = did.since.merges ? Math.max(start, dayOf(did.since.merges)) : today + 1;
  const weekly = today - first + 1 > DID_DAYS;
  const step = weekly ? 7 : 1;
  const from = weekly ? monday(first) : first;
  const columns = Array.from({length: Math.max(0, Math.floor((today - from) / step) + 1)}, (_, i) => {
    const begin = Math.max(from + i * step, first);
    const inIt = merged.filter(p => dayOf(p.merged!) >= begin && dayOf(p.merged!) < from + (i + 1) * step);
    return {
      day: iso(begin), weekly, total: inIt.length,
      parts: repos.map(r => inIt.filter(p => (named.has(shortName(p.repo)) ? shortName(p.repo) : OTHERS) === r.name).length),
    };
  });

  const asked = did.questions.filter(q => within(q.day));
  const leads = ranked(asked.reduce((m, q) => (q.lead ? add(m, shortName(q.lead), q.n) : m), new Map<string, number>()));

  /** Of the days closed since `from` and before `to`, both days since 1970. */
  const closed = (of: 'answered' | 'back', from: number, to = Infinity) =>
    (did.answers?.days ?? []).filter(d => dayOf(d.day) >= from && dayOf(d.day) < to).reduce((n, d) => n + d[of], 0);
  // The last seven days against the seven before, whatever the period.
  const answers = did.answers ? {
    answered: closed('answered', start), back: closed('back', start), open: did.answers.open,
    week: closed('answered', today - 6) / 7, before: closed('answered', today - 13, today - 6) / 7,
  } : null;

  const reviewed = did.prs.filter(p => within(p.reviewed));
  const ready = merged.flatMap(p => (p.ready_min === null ? [] : [p.ready_min])).sort((a, b) => a - b);

  // What a lead stood with no other reason is its team's work, and is not on the card.
  const waits = (did.waits ?? []).filter(w => within(w.day));
  const hours = (on: string, isLead?: boolean) =>
    Math.round(waits.filter(w => w.on === on && (isLead === undefined || w.lead === isLead)).reduce((n, w) => n + w.seconds, 0) / 3600);

  return {
    merged: merged.length, repos, columns,
    toLeads: leads.reduce((n, l) => n + l.n, 0), leads,
    /** Every card raised to the operator: all a hub from before says. */
    toYou: asked.reduce((n, q) => n + (q.lead ? 0 : q.n), 0),
    answers,
    reviewed: reviewed.length, sentBack: reviewed.filter(p => p.sent_back).length,
    p50: at(ready, 0.5), p90: at(ready, 0.9),
    // A hub from before counts no waiting: no rows, not zeros.
    waiting: did.since.waiting ? {you: hours('operator'), lead: hours('lead'), ci: hours('ci'), unknown: hours('unknown', false)} : null,
  };
}

export const minutes = (min: number) => (min < 100 ? `${min} min` : `${Math.round(min / 60)} h`);
