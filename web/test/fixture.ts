import type {Board} from '../src/board.ts';

/** Invented data: two worktrees of one repository, five tasks of which two are open. */
export const BOARD: Board = {
  state: {
    agents: {'agent:studio/acme/cart': {}, 'agent:mini/acme/export': {}},
    tasks: {
      a: {phase: {kind: 'owned', sub: 'working'}},
      b: {phase: {kind: 'queued'}},
      c: {phase: {kind: 'finished', outcome: 'completed'}},
      d: {phase: {kind: 'finished', outcome: 'canceled'}},
      e: {state: 'failed'},
    },
    worktrees: {w1: {state: {host: 'studio', repo: '/src/shop'}}, w2: {state: {host: 'studio', repo: '/src/shop'}}},
    resources: {held: {holder: {}}, free: {}},
    mail: {m1: {mail: {state: 'sent'}}, m2: {mail: {state: 'delivered'}}},
    hosts: {studio: {}, mini: {}},
  },
  findings: [
    {kind: 'stale', subject: 'agent:studio/acme/cart', detail: 'idle for 6h 10m; nothing open'},
    {kind: 'stale', subject: 'agent:mini/acme/export', detail: 'done for 2h 33m; 1 open task'},
    {kind: 'host', subject: 'mini', detail: '5-minute load 36.0 on 8 cores'},
  ],
  inbox: [
    {id: 'q1', ask: {by: 'agent:studio/acme/cart', question: 'Ship the cart?', since: '2026-01-01T00:00:00Z'}},
    {id: 'q2', ask: {by: 'agent:mini/acme/export', question: 'Keep the export?', since: '2026-01-01T00:00:00Z'}, answer: {answer: 'yes'}},
  ],
};

const finding = (kind: string, subject: string, detail: string) => ({kind, subject, detail});
const agent = 'agent:studio/acme/pricing-page-and-plan-comparison-lead';

/** Invented data with long names: one finding for a person, and enough others to scroll. */
export const LONG: Board = {
  state: {
    ...BOARD.state,
    asks: {'ask-9': {by: 'host:studio', question: 'Which of the two export formats should the invoices use from now on?'}},
  },
  findings: [
    finding('rotate', 'agent:studio/acme/coordinator', 'fresh session did not start; the pane is at the shell'),
    ...Array.from({length: 12}, (_, i) => finding('hung', `${agent}-${i}`, 'working for 2h 42m at 1% CPU, worktree unchanged for 9h 36m')),
    ...Array.from({length: 27}, (_, i) => finding('stale', `${agent}-${i}`, 'idle for 12h 33m; 1 open task, 1 uncommitted file')),
    finding('kept', '/home/someone/worktrees/acme/shop/refunds-implementer-second-attempt', 'agent-fleet keep: a_very_long_detail_without_any_space_that_has_to_break_somewhere_in_the_row'),
    finding('brand-new-kind', agent, 'a kind the page does not know'),
  ],
  inbox: [],
};

const ago = (days: number) => new Date(Date.now() - days * 864e5).toISOString();
const builder = 'agent:studio/acme/checkout-address-form-implementer';
const yesterday = ago(1);
const tasks = {
  'task:acme/shop#7': {phase: {kind: 'owned', owner: builder, sub: 'working'}, since: yesterday, title: 'Cart totals', url: 'https://github.com/acme/shop/issues/7'},
  'task:acme/shop#8': {phase: {kind: 'queued'}, since: yesterday, title: 'not a web address', url: 'javascript:alert(1)'},
};

/** Invented data for the Agents and Tasks tables. */
export const TABLES: Board = {
  state: {
    ...BOARD.state,
    agents: {[builder]: {state: 'working', host: 'Mill.local', since: ago(0.1), usage: {cpu_pct: 12, rss_kb: 524288}}},
    roles: {[builder]: {level: 'implementer', domain: 'storefront', lead: 'agent:studio/acme/storefront-implementation-lead'}},
    episodes: {[builder]: {cause: 'permission', detail: 'run the migration'}},
    tasks,
    gates: {g1: {gate: 'release', project: 'shop', sha: '0123456789abcdef', state: 'finished', verdict: 'green', since: ago(1), lanes: {tests: {result: 'green', secs: 90}}}},
  },
  running_on: {[builder]: 'Claude Code · Opus 5.6'},
  // The longest kinds and a counted one: their tags must be whole.
  findings: ['undelivered', 'unanswered', 'duplicate', 'duplicate', 'review-capacity', 'review-capacity'].map(kind => ({kind, subject: builder, detail: `a ${kind} finding`})),
  inbox: [],
  task_window: {total: 3, shipped: 2},
};
export const EVERY_TASK: Board = {
  ...TABLES,
  state: {...TABLES.state, tasks: {...tasks, 'task:acme/shop#1': {phase: {kind: 'finished', outcome: 'completed'}, since: ago(40), title: 'Ended long ago'}} as Board['state']['tasks']},
  task_window: {total: 3, shipped: 3},
};
/** Everything that could be red on Agents and Tasks: what must be, and what must not. */
const run = (days: number) => ({gate: 'release', project: 'shop', sha: '0123456789abcdef', state: 'finished', verdict: 'red', since: ago(days), lanes: {tests: {result: 'red', secs: 90}}});
export const REDS: Board = {
  ...TABLES,
  state: {
    ...TABLES.state,
    agents: {[builder]: {state: 'blocked', host: 'studio', since: ago(0.1)}},
    tasks: {...tasks, 'task:acme/shop#9': {phase: {kind: 'finished', outcome: 'failed'}, since: ago(1), title: 'Failed import'}} as Board['state']['tasks'],
    gates: {old: run(3), new: run(1)},
  },
  findings: ['bug', 'stale'].map(kind => ({kind, subject: builder, detail: `a ${kind} finding`})),
};
