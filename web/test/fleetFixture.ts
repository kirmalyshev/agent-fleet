import type {Told, Disk} from '../src/freed.ts';
import type {Fleet} from '../src/fleet.ts';
import type {Flow, Rest, Stats} from '../src/rest.ts';

/**
 * The moment this data is made at. Its days count from it, so a page that shows them is held at it
 * (`fakeHub`'s `now`): with its own clock, a run over 00:00 UTC is a day ahead of them (#2516).
 */
export const NOW = Date.now();

const at = (minutes: number) => new Date(Date.now() - minutes * 60_000).toISOString();
const REPO = '/Users/dev/code/storefront-checkout-and-payments-service';
const worktree = (path: string, branch: string, more: object = {}) => ({state: {host: 'studio', repo: REPO, path, branch, last_commit: at(95), ...more}});

/** Invented data: long names, one of every kind of row. */
export function fleet(): Fleet {
  const busy = 'agent:studio/storefront/checkout-implementer-with-a-very-long-name';
  const idle = 'agent:studio/storefront/payments-reviewer';
  const loose = 'agent:mini/unplaced/export-helper';
  return {
    state: {
      agents: {
        [busy]: {host: 'studio', state: 'working', since: at(42), usage: {cpu_pct: 37, rss_kb: 812_000}},
        [idle]: {host: 'studio', state: 'idle', since: at(200)},
        [loose]: {host: 'mini', state: 'blocked', since: at(8)},
      },
      tasks: {
        'task:acme/storefront#418': {phase: {kind: 'owned', sub: 'working', owner: busy} as never, title: 'Keep the basket when the payment provider redirects back without a session', url: 'https://example.com/acme/storefront/issues/418', since: at(70)},
        'task:acme/storefront#421': {phase: {kind: 'queued'}, title: 'Show the delivery price before the last step', url: 'javascript:alert(1)', since: at(300)},
      },
      worktrees: {
        w1: worktree(`${REPO}/.worktrees/fix-418-basket-survives-the-redirect`, 'fix/418-basket-survives-the-payment-redirect', {unpushed: 3, dirty: 2}),
        w2: worktree(REPO, 'main', {in_main: true}),
        w3: worktree(`${REPO}/.worktrees/old-banner`, 'chore/remove-the-old-seasonal-banner-for-good', {in_main: true}),
        w4: worktree(`${REPO}/.worktrees/reports`, 'feature/monthly-reports', {unpushed: 1}),
      },
      worktree_procs: {
        w1: {procs: {host: 'studio', path: REPO, procs: 4, rss_kb: 1_400_000, names: ['node', 'vite']}},
        gone: {procs: {host: 'mini', path: '/Users/dev/code/deleted-branch-of-the-export-job', procs: 1, rss_kb: 2048, names: ['sleep'], orphaned: true}},
      },
      blockers: {b1: {task: 'task:acme/storefront#418', what: 'the sandbox key of the payment provider', unblocks_when: 'the key arrives', since: at(20)}},
      episodes: {[loose]: {cause: 'question', detail: 'Asks which export format to keep', since: at(8)}},
      resources: {},
      mail: {},
      hosts: {studio: {}, mini: {}},
    },
    findings: [
      {kind: 'heavy', subject: busy, detail: 'over the memory limit'},
      {kind: 'unpushed', subject: 'w4', detail: '1 commit on no remote'},
      {kind: 'bug', subject: idle, detail: 'an impossible state'},
    ],
    worktree_of: {[busy]: 'w1', [idle]: 'w1'},
  };
}

/** The same fleet with what Resources, Doorbells and Hosts show. */
export function rest(): Rest {
  const data = fleet() as Rest;
  const scope = 'agent:studio/storefront/checkout-implementer-with-a-very-long-name';
  data.state.resources = {
    'lock:studio/integration-test-database-of-the-storefront': {holder: {scope, pid: 4121, cwd: '/Users/dev/code/storefront', since: at(12)}, waiting: [{pid: 88, since: at(3)}]},
    'lock:mini/browser': {holder: null, waiting: []},
  };
  data.state.limits = {'at-most-two-builds': {max: 2, resources: ['lock:studio/build', 'lock:mini/build'], until: at(60)}};
  data.state.quotas = {'claude:team-plan-of-the-storefront': {plan: 'team', exhausted: true, read_at: at(4), windows: [{name: '5h', used_pct: 99.6, resets_at: at(-30)}]}};
  data.state.mail = {
    m1: {from: scope, to: 'agent:mini/unplaced/export-helper', kind: 'ASK', ref: 'acme/storefront#418', text: 'Which export format should the accountant get at the end of the month?', since: at(14), mail: {state: 'sent'}},
    m2: {from: 'agent:mini/unplaced/export-helper', to: scope, kind: 'FYI', text: 'The sandbox key arrived.', since: at(30), mail: {state: 'delivered', at: at(25), rings: 3}},
  };
  data.state.hosts = {
    studio: {agents: 2, ts: at(0), disk_total: 994e9, disk_free: 3.2e9, machine: {cores: 8, load1: 21, load5: 19, load15: 12, memory_used: 41e9, memory_total: 64e9}, disk: {breakdown: [{path: '~/code/storefront/.worktrees', bytes: 88e9}]},
      programs: [{kind: 'claude', source: 'built-in'}, {kind: 'codex', source: 'built-in'}, {kind: 'opencode', source: 'shipped'}, {kind: 'house-reviewer', source: 'local'}]},
    mini: {agents: 1, ts: at(11), disk_total: 500e9, disk_free: 210e9, machine: null},
  };
  return data;
}

export const STATS: Stats = {
  log: {
    doorbells: {sent: 214, delivered: 209, read_unrung: 31, pending: 4, lost: 1, closed: 2, lost_tells: [{id: 'l1', from: 'agent:studio/shop/s-4997', to: 'coordinator', kind: 'QUESTION', text: 'Which export format does the warehouse read?', since: '2026-01-01T00:00:00Z', why: 'never rung: no agent holds the role coordinator'}], retried: 6, total_ms: {p50: 4200, p90: 190_000}, react_ms: {p50: 900}},
    hosts: {studio: {last: {uptime_s: 7200, max_rss_kb: 48_000, rings: 57, ring_failures: 2, herdr_errors: 1, spooled: 0}}},
  },
  hub: {uptime_s: 86_400, max_rss_kb: 310_000, events: 128_441, followers: 3, post_us: {p50: 1800}},
};

export const FLOW: Flow = {
  'storefront-checkout-and-payments-service': {
    lead_min: {n: 12, p50: 34, p90: 180}, lead_kept_min: {n: 3, p50: 50}, fix_rounds: 5, idle_seat_s: 9000,
    waiting: [{pr: 13867, state: 'ready', age_s: 4000, why: 'every reviewer seat of the plan is taken until the quota window resets'}],
  },
};

// Invented: a day's gigabytes by repository, and by what its record does not say.
const FREED = [9, 0, 0, 0, 4, 0, 21, 38, 17, 92, 6, 29, 11, 24, 33, 12, 16].flatMap((gb, i) => {
  const day = new Date(NOW - (16 - i) * 86_400_000).toISOString().slice(0, 10);
  const cut = (repo: string | null, host: string, bytes: number, swept = false) =>
    ({day, host, repo, swept, bytes, cleanups: Math.ceil(bytes / 3e9), largest: Math.min(bytes, 4e9)});
  if (!gb) return [];
  if (i === 14) return [cut('storefront', 'studio', 12e9), cut(null, 'studio', 21e9, true)];
  return [
    cut('storefront', 'studio', gb * 0.6e9), cut('payments', 'studio', gb * 0.3e9), cut('docs-site', 'mini', gb * 0.1e9),
    ...(i % 5 === 1 ? [cut(null, 'mini', 4e9, true)] : []),
  ];
});
const total = FREED.reduce((n, c) => n + c.bytes, 0);
const cleanups = FREED.reduce((n, c) => n + c.cleanups, 0);
const since = new Date(NOW - 16 * 86_400_000).toISOString();
const byDay: Record<string, {cleanups: number}> = {};
for (const c of FREED) byDay[c.day] = {cleanups: (byDay[c.day]?.cleanups ?? 0) + c.cleanups};
export const DISK: Told & {measured: Disk} = {
  since, cleanups,
  measured: {since, total, cleanups, per_cleanup: total / cleanups, days: 17, per_day: total / 17, cuts: FREED, by_day: byDay},
};
