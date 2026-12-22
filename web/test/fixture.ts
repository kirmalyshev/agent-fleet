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
  findings: [{}, {}, {}],
  inbox: [
    {id: 'q1', ask: {by: 'agent:studio/acme/cart', question: 'Ship the cart?', since: '2026-01-01T00:00:00Z'}},
    {id: 'q2', ask: {by: 'agent:mini/acme/export', question: 'Keep the export?', since: '2026-01-01T00:00:00Z'}, answer: {answer: 'yes'}},
  ],
};
