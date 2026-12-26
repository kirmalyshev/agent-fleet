// Made-up token counts for the board and the Stats card (#1721).
import {didOfDays} from './didFixture.ts';
import {diskOf, TODAY} from './diskFixture.ts';
import {BOARD} from './fixture.ts';

const A = (name: string) => `agent:studio/shop/${name}`;
const agent = (state: string) => ({host: 'studio', state, since: `${TODAY}T12:00:00Z`});
const task = (title: string) => ({project: 'recipes-app', title, url: null, state: 'working', owner: A('export'), since: `${TODAY}T12:00:00Z`, blocked_by: [], handoffs: [], lead: A('app-lead')});
const sum = (output: number | null, input: number | null, partial?: string[]) => ({output, input, ...(partial && {partial})});
const BLIND = 'a program that tells no counts did some of the work';
const TASKS: [string, string, ReturnType<typeof sum>][] = [
  ['41', 'Shopping list export', sum(1_200_000, 388_000_000)],
  ['57', 'Offline recipes', sum(650_000, 160_000_000)],
  ['38', 'Scale a recipe by servings', sum(420_000, 102_000_000, [BLIND])],
  ['60', 'Photo upload from the phone', sum(312_000, 76_000_000)],
  ['44', 'Search by ingredient', sum(null, null, [BLIND])],
];

export const board = {
  ...BOARD,
  state: {
    ...BOARD.state,
    agents: {[A('app-lead')]: agent('idle'), [A('export')]: agent('working'), [A('offline')]: agent('working')},
    roles: {[A('app-lead')]: {level: 'domain-lead'}},
    episodes: {},
    tasks: Object.fromEntries(TASKS.map(([n, title]) => [`task:recipes-app/${n}`, task(title)])),
  },
  under: {[A('export')]: A('app-lead'), [A('offline')]: A('app-lead')},
};

export const counted = {
  ...board,
  tokens: {
    tasks: Object.fromEntries(TASKS.map(([n, , used]) => [`task:recipes-app/${n}`, used])),
    teams: {[A('app-lead')]: sum(3_200_000, 910_000_000, [BLIND])},
    team_days: 7,
  },
};

const day = (d: number) => new Date(Date.parse(TODAY) - d * 86_400_000).toISOString().slice(0, 10);
export const card = {
  from: day(6),
  to: day(0),
  total: sum(6_400_000, 1_700_000_000, [BLIND]),
  models: [{model: 'claude-opus-5-6', output: 3_900_000}, {model: 'claude-sonnet-5-6', output: 2_400_000}, {model: 'claude-haiku-5-5', output: 90_000}],
  days: [[6, 3, 2, 0], [5, 5, 3, 1], [4, 4, 4, 0], [3, 8, 5, 0], [2, 6, 9, 1], [1, 9, 11, 1], [0, 4, 6, 0]].map(([d, ...n]) => ({day: day(d!), output: n.map(v => v * 100_000)})),
  leads: ([['coordinator', 6_400_000], ['app-lead', 3_200_000], ['server-lead', 2_100_000], ['web-lead', 900_000], ['docs-lead', 140_000]] as const)
    .map(([name, output], i) => ({id: A(name), name, ...sum(output, output * 270, i ? undefined : [BLIND])})),
  tasks: TASKS.slice(0, 5).map(([n, title, used]) => ({id: `task:recipes-app/${n}`, name: `recipes-app/${n} ${title}`, ...used})),
};

export const answers = (served: unknown, tokens?: unknown): Record<string, unknown> => ({'/board': served, '/did': didOfDays(), '/disk': diskOf(), ...(tokens ? {'/tokens': tokens} : {})});

/** The same counts once a price can be said of them: one at list price, one with a part off it, one unknown. */
const OFF = {tokens: 2_100_000, why: ['fast']};
const PRICED = {on: '2026-12-26', own: false};
const at = <T>(sum: T, price: string, off?: typeof OFF) => ({...sum, price, ...(off && {off})});
const PRICES: Record<string, [string, (typeof OFF)?]> = {
  '41': ['$241'], '57': ['at least $98.00', OFF], '38': ['at least $63.00'], '60': ['price unknown'], '44': ['price unknown'],
};
const priceOf = (id: string) => PRICES[id.slice(id.lastIndexOf('/') + 1)]!;

export const pricedBoard = {
  ...counted,
  tokens: {
    ...counted.tokens,
    tasks: Object.fromEntries(Object.entries(counted.tokens.tasks).map(([id, used]) => [id, at(used, ...priceOf(id))])),
    teams: {[A('app-lead')]: at(counted.tokens.teams[A('app-lead')]!, 'at least $540', OFF)},
    priced: PRICED,
  },
};

export const pricedCard = {
  ...card,
  total: at(card.total, 'at least $1,120', OFF),
  priced: PRICED,
  models: card.models.map((m, i) => ({...m, price: ['$830', '$290', 'price unknown'][i]!})),
  leads: card.leads.map((l, i) => at(l, ['at least $1,120', 'at least $540', '$410', '$170', 'price unknown'][i]!)),
  tasks: card.tasks.map(t => at(t, priceOf(t.id)[0])),
};
