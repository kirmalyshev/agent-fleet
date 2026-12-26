// Invented data for the Kanban tab's tests and pictures; its questions are the fake hub's Inbox rows.
import {inbox} from './fakeHub.ts';

const ago = (minutes: number) => new Date(Date.now() - minutes * 60_000).toISOString();
const AGENT = 'agent:studio/acme/checkout-address-form-implementer';
const WRITER = 'agent:mini/acme/release-notes-and-changelog-writer-implementer';

export function fleet() {
  const owned = (owner: string) => ({kind: 'owned', owner, sub: 'working'});
  const asks = Object.fromEntries(inbox().map(({id, ask}) => [id, ask]));
  return {
    agents: {
      [AGENT]: {state: 'working', host: 'studio', since: ago(12)},
      [WRITER]: {state: 'idle', host: 'mini', since: ago(30)},
      'agent:mini/acme/search-index-rebuild-implementer': {state: 'blocked', host: 'mini', since: ago(50)},
      'agent:studio/acme/dark-theme-contrast-implementer': {state: 'working', host: 'studio', since: ago(5)},
      'agent:studio/acme/spare-hands': {state: 'idle', host: 'studio', since: ago(90)},
    },
    roles: {[AGENT]: {lead: 'agent:studio/acme/storefront-lead'}},
    tasks: {
      'task:acme/storefront#104': {phase: owned(AGENT), since: ago(200), title: 'Checkout: one address form for delivery and billing', url: 'https://github.com/acme/storefront/issues/104'},
      'task:acme/search#17': {phase: owned('agent:mini/acme/search-index-rebuild-implementer'), since: ago(400), title: 'Search: rebuild the index without downtime'},
      'task:acme/storefront#99': {phase: owned('agent:studio/acme/dark-theme-contrast-implementer'), since: ago(100), title: 'Dark theme: fix the contrast of prices', url: 'https://github.com/acme/storefront/pull/112'},
      'task:acme/storefront#70': {phase: {kind: 'orphaned', last_owner: 'agent:studio/acme/gone', released_at: ago(3000)}, since: ago(5000), title: 'nobody-holds-this'},
      'task:acme/storefront#88': {phase: {kind: 'finished', outcome: 'completed', last_owner: AGENT}, since: ago(900), title: 'shipped-yesterday'},
      'task:acme/storefront#80': {phase: {kind: 'finished', outcome: 'canceled'}, since: ago(950), title: 'An old banner'},
      'task:acme/storefront#81': {phase: {kind: 'finished', outcome: 'failed'}, since: ago(960), title: 'Import of the old catalogue'},
    },
    asks: {
      ...asks,
      low: {by: WRITER.replace('writer', 'reader'), task: 'task:acme/shop#7', question: 'Rename the column or keep the name?', options: ['Rename it', 'Keep the name'], recommendation: 'Keep the name', since: ago(20)},
    },
    blockers: {b1: {task: 'task:acme/search#17', what: 'quota: resets at 16:00', since: ago(41)}},
    queued: Object.fromEntries(
      Array.from({length: 60}, (_, i) => [`q${i}`, {by: 'agent:studio/acme/storefront-lead', since: ago(i), request: {target: `queued-${String(i).padStart(2, '0')}`, host: 'studio', reason: 'waits for a free slot'}}]),
    ),
  };
}
