// Invented data: the goals of one invented shop, with the hard cases of the approved pictures.
import type {Board} from '../src/board.ts';
import type {GoalPage, GoalRow, GoalsBoard, GoalTask} from '../src/goals.ts';
import {BOARD} from './fixture.ts';

const ago = (minutes: number) => new Date(Date.now() - minutes * 60_000).toISOString();
const H = 60;
const D = 1440;
export const agent = (name: string) => `agent:studio/acme/${name}`;
const issue = (n: number) => ({url: `https://example.com/acme/storefront/issues/${n}`, ref: `acme/storefront#${n}`});
const pull = (number: number, says?: string) => ({number, url: `https://example.com/acme/storefront/pull/${number}`, ...(says && {says})});

const LONG =
  'Every price on the site is the price the customer pays in the end: tax, delivery and the small-order fee are in it from the first page on, in the customer’s own currency, and nothing is added at the last step.';
export const CHECKOUT = 'goal:one-page-checkout';
export const WORDS = 'A customer can pay on one page, without an account.';

type More = Partial<GoalRow> & {lead?: GoalRow['lead']};
const row = (slug: string, project: string, text: string, done: number, all: number, moved: number, more: More = {}): GoalRow => ({
  id: `goal:${slug}`,
  project,
  text,
  mark: 'working',
  tasks: {done, all, blocked: 0},
  moved: ago(moved),
  ...more,
});
const lead = (name: string) => ({agent: agent(name)});

export function goalsBoard(): GoalsBoard {
  const rows = [
    row('one-page-checkout', 'storefront', WORDS, 9, 14, 50, {mark: 'asking', lead: lead('checkout-lead'), behind: {works: 2, current: 3}, waits: {n: 2}, tasks: {done: 9, all: 14, blocked: 1}}),
    row('fast-pages', 'storefront', 'Product pages open in under a second on a phone.', 11, 12, 5 * H, {mark: 'asking', lead: lead('page-speed-lead'), waits: {n: 1, ask: 'close'}}),
    row('returns', 'storefront', 'Returns work without writing to support.', 0, 0, 35, {mark: 'none'}),
    row('no-downtime', 'storefront', 'The site is never down for a release.', 4, 7, H, {lead: {...lead('release-lead'), goneSince: ago(6 * H)}}),
    row('buy-without-seeing', 'storefront', 'Someone who cannot see can buy without help.', 3, 8, 6 * D, {mark: 'stuck', lead: lead('accessibility-lead'), tasks: {done: 3, all: 8, blocked: 1}, stillDays: 6}),
    row('full-price', 'storefront', LONG, 11, 22, 9 * H, {lead: lead('prices-lead'), notLooked: {tasks: 4, since: 2}, tasks: {done: 11, all: 22, blocked: 1}}),
    row('typo-search', 'search', 'A customer finds a product even with a typing mistake, also_with_a_very_long_word_that_has_nowhere_to_break_at_all_and_more.', 6, 9, 35, {mark: 'asking', lead: lead('search-lead'), waits: {n: 1}}),
    row('app-in-stores', 'shop-app', 'The app is in both app stores.', 12, 19, H, {mark: 'asking', lead: lead('store-app-lead'), waits: {n: 1, ask: 'change'}}),
  ];
  const of = (name: string) => rows.filter(r => r.lead && !r.lead.goneSince && r.lead.agent === agent(name)).map(r => r.id);
  const group = (name: string) => ({lead: lead(name), goals: of(name)});
  return {
    rows,
    projects: ['storefront', 'search', 'shop-app'].map(name => ({name, decisions: {open: 1, made: 2}, noGoal: {open: 0, working: 0}, reached: 0})),
    byLead: [
      {goals: ['goal:returns']},
      {lead: {...lead('release-lead'), goneSince: ago(6 * H)}, goals: ['goal:no-downtime']},
      ...['store-app-lead', 'checkout-lead', 'page-speed-lead', 'search-lead', 'accessibility-lead'].map(group),
      {lead: lead('stock-lead'), goals: [], noGoalSince: ago(3 * H)},
      group('prices-lead'),
    ],
    leads: [agent('checkout-lead'), agent('search-lead')],
    counts: {goals: rows.length, waits: 5, still: 1, nobody: 2},
    inbox: 5,
    waiting: [],
    fresh: [],
    noted: [],
  };
}

/** The board a hub with goals sends. */
export function withGoals(): Board {
  return {
    ...BOARD,
    state: {
      ...BOARD.state,
      agents: {
        [agent('checkout-lead')]: {state: 'working', since: ago(20)},
        [agent('order-button-words')]: {state: 'idle', since: ago(150)},
      },
    },
    inbox: [{id: 'q1', blocks: true, ask: {by: agent('checkout-lead'), question: 'What should the order button say?', since: ago(2 * H)}}],
    goals: goalsBoard(),
    given: {coordinator: agent('coordinator'), sent: []},
  };
}

const task = (id: number, kind: GoalTask['kind'], title: string, since: number, more: Partial<GoalTask> = {}): GoalTask => ({
  id: `task:acme/storefront#${id}`,
  kind,
  title,
  since: ago(since),
  ...issue(id),
  ...more,
});

export function goalPage(): GoalPage {
  return {
    id: CHECKOUT,
    project: 'storefront',
    phase: 'open',
    words: {version: 3, text: WORDS, known: 'An order goes through on a phone in under a minute, with no sign-in, in all five countries.', by: 'you', at: ago(45)},
    versions: 3,
    waits: 2,
    asks: [{id: 'q1', holds: {title: 'The order button says what happens next', ...issue(212), pr: pull(231, 'checks pass, ready to merge once you choose')}}],
    forYou: [{id: 'w1', what: 'Check addresses in Ireland', pr: pull(221), since: ago(3 * D), agentGone: true}],
    lead: lead('checkout-lead'),
    behind: {works: 2, newIn: [{was: 'two minutes', now: 'a minute'}], toldAt: ago(44), notLooked: 5},
    said: {text: 'Address, delivery and card are on one page now.', at: ago(2 * H)},
    counts: {done: 9, all: 14, working: 3, blocked: 1, todo: 1, moved: ago(50)},
    others: [{id: 'w2', what: 'A test account for card payments', on: 'the bank', since: ago(4 * D), followed: false}],
    tasks: [
      task(209, 'blocked', 'Tax for all five countries on the one page', 26 * H, {why: 'The tax rates for two countries are not in the shared list yet.'}),
      task(212, 'working', 'The order button says what happens next', 6 * H, {pr: pull(231, 'checks pass'), agents: [{agent: agent('order-button-words'), does: 'writes the code'}]}),
      ...Array.from({length: 7}, (_, i) => task(300 + i, 'todo', `Measure step ${i + 1} of an order on a phone`, 2 * D, i ? {} : {notLooked: true})),
      ...Array.from({length: 9}, (_, i) => task(180 + i, 'done', `Done part ${i + 1} of the checkout`, (i + 1) * D)),
    ],
    decisions: [
      {id: 'd1', words: 'Keep paying by invoice, but only for firms.', noted: {by: agent('checkout-lead'), said: 'chat'}, at: ago(2 * H), version: 2, changes: {at: ago(6 * D), question: 'Pay by invoice: keep it?', words: 'Drop it.'}},
      {id: 'd2', words: 'No gift cards on the first day.', noted: {by: agent('checkout-lead'), said: 'chat'}, at: ago(4 * H), struck: {id: 's1', at: ago(3 * H)}},
    ],
    decisionsAll: 2,
  };
}
