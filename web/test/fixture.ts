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
  inbox: [{}, {answer: {}}],
};
