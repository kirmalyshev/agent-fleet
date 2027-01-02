// Invented data: the goals of one invented shop, with the hard cases of the approved pictures.
import type {Talk} from '../src/say.ts';
import type {Board} from '../src/board.ts';
import type {Decisions, History, NoGoal, Reached, GoalPage, GoalRow, GoalsBoard, GoalTask} from '../src/goals.ts';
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
export const GIFT_ID = 'goal:gift-to-another';
export const GIFT = 'A gift can be sent to another address, with a message.';
export const WORDS = 'A customer can pay on one page, without an account.';

type More = Partial<GoalRow> & {lead?: GoalRow['lead']};
const row = (slug: string, project: string, text: string, done: number, all: number, moved: number, more: More = {}): GoalRow => ({
  id: `goal:${slug}`,
  project,
  text,
  version: 3,
  mark: 'working',
  tasks: {done, all, blocked: 0},
  moved: ago(moved),
  ...more,
});
const lead = (name: string) => ({agent: agent(name)});

/** The bar and the line the hub works out for a row; a proposed goal has no line. */
function stand(r: GoalRow): GoalRow {
  const {done, all, blocked} = r.tasks;
  const working = Math.min(2, all - done - blocked);
  const way = {done, working, yours: 0, held: blocked, todo: all - done - blocked - working};
  if (r.waits?.ask === 'accept') return {...r, way};
  const holds: GoalRow['holds'] = r.waits?.n
    ? {line: 'operator', text: r.waits.ask ? 'Waits for you' : 'Waits for your answer', since: ago(2 * H), rest: r.waits.ask === 'close' ? 'Close it?' : r.waits.ask === 'change' ? 'Change it?' : 'What should the order button say?'}
    : r.stillDays
      ? {line: 'stuck', text: `Has not moved for ${r.stillDays} days: its agent waits for a review`}
      : !r.lead
        ? {line: 'stuck', text: 'Nobody leads it, and nobody works on it', since: ago(35)}
        : {line: 'moves', text: '3 finished since yesterday'};
  return {...r, way, holds};
}

export function goalsBoard(): GoalsBoard {
  const rows = [
    row('one-page-checkout', 'storefront', WORDS, 9, 14, 50, {mark: 'asking', lead: lead('checkout-lead'), behind: {works: 2, current: 3}, waits: {n: 2}, tasks: {done: 9, all: 14, blocked: 1}}),
    row('fast-pages', 'storefront', 'Product pages open in under a second on a phone.', 11, 12, 5 * H, {mark: 'asking', lead: lead('page-speed-lead'), waits: {n: 1, ask: 'close'}}),
    row('gift-to-another', 'storefront', GIFT, 0, 3, 5, {mark: 'none', waits: {n: 0, ask: 'accept'}}),
    row('firm-invoices', 'storefront', 'A firm gets its invoice without asking for it.', 0, 2, 5, {mark: 'none', lead: lead('prices-lead'), waits: {n: 0, ask: 'accept'}}),
    row('returns', 'storefront', 'Returns work without writing to support.', 0, 0, 35, {mark: 'none'}),
    row('no-downtime', 'storefront', 'The site is never down for a release.', 4, 7, H, {lead: {...lead('release-lead'), gone: true, goneSince: ago(6 * H)}}),
    row('buy-without-seeing', 'storefront', 'Someone who cannot see can buy without help.', 3, 8, 6 * D, {mark: 'stuck', lead: lead('accessibility-lead'), tasks: {done: 3, all: 8, blocked: 1}, stillDays: 6}),
    row('old-shop-off', 'storefront', 'The old shop can be switched off.', 38, 64, 25, {lead: lead('old-shop-move-lead'), tasks: {done: 38, all: 64, blocked: 2}}),
    row('support-view', 'storefront', 'Support sees what the customer sees.', 5, 6, 3 * H, {lead: lead('support-tools-lead')}),
    row('full-price', 'storefront', LONG, 11, 22, 9 * H, {lead: lead('prices-lead'), notLooked: {tasks: 4, since: 2}, tasks: {done: 11, all: 22, blocked: 1}}),
    row('why-they-leave', 'storefront', 'We know why people leave the basket.', 1, 5, 20 * H, {lead: lead('support-tools-lead')}),
    row('typo-search', 'search', 'A customer finds a product even with a typing mistake, also_with_a_very_long_word_that_has_nowhere_to_break_at_all_and_more.', 6, 9, 35, {mark: 'asking', lead: lead('search-lead'), waits: {n: 1}}),
    row('app-in-stores', 'shop-app', 'The app is in both app stores.', 12, 19, H, {mark: 'asking', lead: lead('store-app-lead'), waits: {n: 1, ask: 'change'}}),
    row('basket-moves', 'shop-app', 'Nobody loses their basket when they change phones.', 2, 5, 2 * D, {lead: lead('store-app-lead')}),
  ].map(stand);
  const of = (name: string) => rows.filter(r => r.lead && !r.lead.goneSince && r.lead.agent === agent(name)).map(r => r.id);
  const group = (name: string) => ({lead: lead(name), goals: of(name)});
  const lines = (line: string) => rows.filter(r => r.holds?.line === line).length;
  return {
    rows,
    sums: {goals: lines('moves') + lines('operator') + lines('stuck'), moving: lines('moves'), waiting: lines('operator'), stuck: lines('stuck')},
    projects: [
      {name: 'storefront', decisions: {open: 2, made: 13}, noGoal: {open: 5, working: 2}, reached: 2},
      {name: 'search', decisions: {open: 1, made: 1}, noGoal: {open: 1, working: 0}, reached: 0},
      {name: 'shop-app', decisions: {open: 1, made: 1}, noGoal: {open: 0, working: 0}, reached: 0},
    ],
    byLead: [
      {goals: [GIFT_ID, 'goal:returns']},
      {lead: {...lead('release-lead'), gone: true, goneSince: ago(6 * H)}, goals: ['goal:no-downtime']},
      ...['store-app-lead', 'checkout-lead', 'page-speed-lead', 'search-lead', 'accessibility-lead'].map(group),
      {lead: lead('stock-lead'), goals: [], noGoalSince: ago(3 * H)},
      ...['support-tools-lead', 'prices-lead', 'old-shop-move-lead'].map(group),
    ],
    leads: [agent('checkout-lead'), agent('search-lead')],
    counts: {goals: rows.length - 2, proposed: 2, waits: 5, still: 1, nobody: 2},
    inbox: 5,
    waiting: [],
    fresh: [],
    noted: [],
    notedAll: 0,
  };
}

/** The board a hub with goals sends. */
export function withGoals(): Board {
  return {
    ...BOARD,
    state: {
      ...BOARD.state,
      agents: {
        ...Object.fromEntries(
          ['checkout-lead', 'store-app-lead', 'page-speed-lead', 'search-lead', 'stock-lead', 'support-tools-lead', 'prices-lead', 'old-shop-move-lead'].map(name => [agent(name), {state: 'working', since: ago(20)}]),
        ),
        [agent('accessibility-lead')]: {state: 'idle', since: ago(40)},
        [agent('checkout-tax-rates')]: {state: 'idle', since: ago(25 * H)},
        [agent('order-button-words')]: {state: 'idle', since: ago(150)},
        [agent('checkout-guest-order')]: {state: 'working', since: ago(12)},
        [agent('review-233')]: {state: 'done', since: ago(40)},
        [agent('checkout-card-field')]: {state: 'working', since: ago(48)},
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
    said: {text: 'Address, delivery and card are on one page now. The words on the order button wait for you; tax waits for the rates of two countries.', at: ago(2 * H)},
    counts: {done: 9, all: 14, working: 3, blocked: 1, todo: 1, moved: ago(50)},
    others: [{id: 'w2', what: 'A test account for card payments', on: 'the bank', since: ago(4 * D), followed: false}],
    tasks: [
      task(209, 'blocked', 'Tax for all five countries on the one page', 26 * H, {why: 'The tax rates for two countries are not in the shared list yet.', agents: [{agent: agent('checkout-tax-rates'), does: 'writes the code'}]}),
      task(212, 'working', 'The order button says what happens next', 6 * H, {pr: pull(231, 'checks pass, ready to merge once you choose'), agents: [{agent: agent('order-button-words'), does: 'writes the code'}]}),
      task(214, 'working', 'Pay without an account, and keep the order by e-mail', 3 * H, {pr: pull(233, 'in review, one change asked for'), agents: [{agent: agent('checkout-guest-order'), does: 'writes the code'}, {agent: agent('review-233'), does: 'reviews the pull request'}]}),
      task(216, 'working', 'Card field: say what is wrong while it is typed', 50, {agents: [{agent: agent('checkout-card-field'), does: 'writes the code'}]}),
      task(219, 'todo', 'Measure how long an order takes on a phone', 2 * D),
      ...['One address form for delivery and billing', 'Delivery price before the last step', 'Remove the second “review your order” page', 'Keep the basket when the payment page comes back', 'Phone keyboard: numbers for the card, letters for the name', 'Errors stand beside the field they are about', 'The basket can be changed on the payment page', 'Payment with the phone’s own wallet', 'Old checkout addresses lead to the new page'].map((title, i) => task(180 + i * 3, 'done', title, (i + 1) * D)),
    ],
    decisions: [
      {id: 'd1', words: 'Keep paying by invoice, but only for firms.', noted: {by: agent('checkout-lead'), said: 'chat'}, at: ago(2 * H), version: 2, changes: {at: ago(6 * D), question: 'Pay by invoice: keep it?', words: 'Drop it.'}},
      {id: 'd2', words: 'No gift cards on the first day.', noted: {by: agent('checkout-lead'), said: 'chat'}, at: ago(4 * H), struck: {id: 's1', at: ago(3 * H)}, version: 2},
      {id: 'd3', question: 'Which countries must work on the first day?', words: 'All five. Do not start with one.', noted: {by: agent('checkout-lead'), said: 'chat'}, at: ago(D), version: 2},
    ],
    decisionsAll: 7,
  };
}

/** The leads' own answers, as `who=leads` gives them. */
export function byLeads(): Decisions {
  return {...decisions(), groups: [{goal: {id: CHECKOUT, text: WORDS}, decisions: [{id: 'l1', question: 'Which tax table do we read?', words: 'The shared one.', answeredBy: agent('checkout-lead'), at: ago(2 * D)}]}]};
}

/** A project's decisions page. */
export function decisions(): Decisions {
  const made = goalPage().decisions!;
  return {
    project: 'storefront',
    chatSince: ago(2 * D),
    counts: {open: 2, made: 13, struck: 1},
    open: [{ask: 'q1'}, {goal: {id: GIFT_ID, text: 'Product pages open in under a second on a phone.'}, kind: 'close'}],
    groups: [
      {goal: {id: CHECKOUT, text: WORDS}, decisions: [{...made[0], canStrike: true}, {...made[1], canUndo: true}, {...made[2], canStrike: true}, {id: 'd4', question: 'Turn old invoices into text?', words: 'Yes, that is worth 40 euros', at: ago(9 * D), was: 'No.'}]},
      {decisions: [{id: 'd5', question: 'Update the payment library before the holidays?', words: 'Wait until January', at: ago(3 * D)}]},
    ],
    comments: [{id: 'c1', question: 'Show tax as its own line?', words: 'What do other shops do?', at: ago(4 * D), markedBy: agent('prices-lead')}],
    byLeads: 23,
  };
}

const run = (text: string, mark?: 'gone' | 'new') => ({text, mark});

export const history = (): History => ({
  text: WORDS,
  versions: [
    {
      version: 3, text: WORDS, known: 'An order goes through on a phone in under a minute.', how: 'changed', by: 'you', at: ago(45), done: 0, why: 'Two minutes is what the old shop takes.',
      diff: {known: {was: [run('under'), run('two minutes.', 'gone')], now: [run('under'), run('a minute.', 'new')]}},
    },
    {
      version: 2, text: WORDS, known: 'An order goes through on a phone in under two minutes.', how: 'changed', by: agent('checkout-lead'), accepted: true, at: ago(5 * D), done: 6,
      diff: {text: {was: [run('A customer can pay on one page.')], now: [run('A customer can pay on one page,'), run('without an account.', 'new')]}},
      again: {known: {was: [run('under'), run('a minute.', 'gone')], now: [run('under'), run('two minutes.', 'new')]}},
    },
    {version: 1, text: 'A customer can pay on one page.', how: 'written', by: 'you', at: ago(21 * D), done: 3},
  ],
});

export const noGoal = (): NoGoal => ({
  tasks: [
    task(640, 'working', 'Footer: the year is still last year’s', H),
    task(633, 'todo', 'Update the payment library', 2 * D),
  ],
  goals: [
    {id: CHECKOUT, text: WORDS, project: 'storefront'},
    {id: 'goal:app-in-stores', text: 'The app is in both app stores.', project: 'shop-app'},
  ],
});

export const reached = (): Reached => ({goals: [{id: 'goal:one-address', text: 'One address form is enough.', outcome: 'reached', at: ago(9 * D), lead: agent('checkout-lead')}]});

export const closing = (): NonNullable<GoalPage['closing']> => ({
  proposal: 'pc1', by: agent('checkout-lead'), version: 3, at: ago(5 * H), reached: ['An order goes through in 48 seconds.', 'No sign-in in all five countries.'],
  left: [{title: 'The size guide opens without a new page', ...issue(500)}], why: 'It is nicer to have, and the goal holds without it.',
});

export const change = (): NonNullable<GoalPage['change']> => ({
  proposal: 'pp1', by: agent('checkout-lead'), at: ago(H), why: 'The bank takes six weeks to check a new shop.', on: 3,
  diff: {text: {was: [run('A customer can pay on one page,'), run('without an account.', 'gone')], now: [run('A customer can pay on one page,'), run('with or without an account.', 'new')]}},
});

/** A goal the coordinator wrote for work that was open, not accepted yet. */
export const proposedPage = (): GoalPage => ({
  id: GIFT_ID,
  project: 'storefront',
  phase: 'proposed',
  words: {version: 1, text: GIFT, known: 'A gift arrives with its message, and the price is not on the slip.', by: agent('coordinator'), at: ago(5)},
  versions: 1,
  waits: 0,
  asks: [],
  forYou: [],
  counts: {done: 0, all: 3, working: 1, blocked: 0, todo: 2, moved: ago(5)},
  others: [],
  tasks: [
    task(241, 'working', 'A message field on the order', 40, {agents: [{agent: agent('checkout-card-field'), does: 'writes the code'}]}),
    task(243, 'todo', 'Leave the price off the slip', 2 * D),
    task(244, 'todo', 'A second delivery address', 3 * D),
  ],
  decisions: [],
  decisionsAll: 0,
});

/** `GET /board/say?goal=` of the checkout goal: nothing said yet, or with the lead's answers. */
export const goalTalk = (isAnswered: boolean): Talk => ({
  to: {agent: agent('checkout-lead'), as: 'lead'},
  questions: [],
  said: isAnswered ? [{id: 'm1', text: 'Can a customer pay by invoice on the new page?', to: agent('checkout-lead'), since: ago(2 * H), state: 'read'}] : [],
  answers: isAnswered
    ? [
        {id: 'a1', by: agent('checkout-lead'), text: 'Address, delivery and card are on one page now.', at: ago(3 * H)},
        {id: 'a2', by: agent('checkout-lead'), text: 'Not yet: invoices are for firms only, and that field comes next week.', at: ago(H + 40)},
        {id: 'a3', by: agent('checkout-lead'), text: 'The page is nearly done; the words on the order button wait for you.', at: ago(H + 39)},
      ]
    : [],
});
