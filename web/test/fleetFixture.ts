import type {Fleet} from '../src/fleet.ts';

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
      blockers: {b1: {task: 'task:acme/storefront#418', what: 'the sandbox key of the payment provider', unblocks_when: 'the key arrives'}},
      episodes: {[loose]: {cause: 'question', detail: 'Asks which export format to keep'}},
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
