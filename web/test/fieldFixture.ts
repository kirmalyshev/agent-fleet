// What `GET /did/field` and `GET /disk` answer for an invented team with a recipes app: the data
// of the tests and of the README's picture (`statsPicture.ts`). Every name and number is made up.
import type {Field, Split} from '../src/field.ts';
import type {Told} from '../src/freed.ts';
import type {List, NameRow, Names, SentBack} from '../src/names.ts';
import type {Did} from '../src/overview.ts';

export const TODAY = '2026-03-22';
export const DAYS = ['16', '17', '18', '19', '20', '21', '22'].map(d => `2026-03-${d}`);
const TEAMS = ['app-lead', 'web-lead', 'data-lead'];
const REPOS = ['ladle/recipes-app', 'ladle/recipes-web', 'ladle/recipes-server'];
const PER_DAY = [34, 52, 41, 63, 57, 22, 30];
const MODELS = [['model-large', 25], ['model-small', 5]] as const;

const at = (day: string, i: number) => `${day}T${String(8 + (i % 12)).padStart(2, '0')}:${String((i * 7) % 60).padStart(2, '0')}:00Z`;

function split(name: string | undefined, large: number, small: number): Split {
  return {
    name, output: large + small, price: `$${Math.round((large * 25 + small * 5) / 1e6)}`,
    models: MODELS.map(([model, rate], i) => ({model, output: i ? small : large, price: `$${Math.round(((i ? small : large) * rate) / 1e6)}`})),
  };
}

/** The 30 days the page asks for at most. */
export const MONTH = Array.from({length: 30}, (_, i) => new Date(Date.parse(TODAY) - (29 - i) * 86_400_000).toISOString().slice(0, 10));

export function fieldOf(days = DAYS): Field {
  const changes: Field['changes'] = [];
  days.forEach((day, d) => {
    for (let i = 0; i < PER_DAY[d % 7]; i++) {
      const pr = 100 + changes.length;
      changes.push({
        repo: REPOS[(i + d) % 3], pr, at: at(day, i), team: i % 11 === 10 ? undefined : TEAMS[i % 5 % 3], sent_back: i % 6 === 0,
        ...(i % 3 === 0 ? {title: `Scale the servings of recipe ${pr}`} : i % 3 === 1 ? {task_title: 'Offline recipes'} : {}),
      });
    }
  });
  const questions: Field['questions'] = DAYS.flatMap((day, d) => Array.from({length: 4 + (d % 3)}, (_, i) => ({
    id: `q${d}-${i}`, at: at(day, i), by: 'agent:ladle/kitchen/worker', project: 'recipes-app', team: TEAMS[i % 3],
    ...(d >= 5 ? {text: 'Ship the grocery list before the meal planner?'} : {}),
  })));
  const cells: Field['tokens']['cells'] = DAYS.flatMap((day, d) => TEAMS.map((team, t) => ({day, team, project: REPOS[t].slice(6), output: (9 - 2 * t + (d % 3)) * 100_000})));
  const byTeam = TEAMS.map((team, t) => {
    const output = cells.filter(c => c.team === team).reduce((n, c) => n + c.output, 0);
    return split(team, Math.round(output * (0.3 + t * 0.2)), output - Math.round(output * (0.3 + t * 0.2)));
  });
  const output = byTeam.reduce((n, s) => n + s.output, 0);
  return {
    from: days[0], to: TODAY, since: {changes: '2026-03-01', questions: '2026-03-01', tokens: '2026-03-01'},
    changes, questions,
    firsts: Array.from({length: 24}, (_, i) => ({task: `task:recipes-app/${i + 1}`, title: `Offline recipes, part ${i + 1}`, url: `https://github.com/ladle/recipes-app/issues/${i + 1}`, team: TEAMS[i % 3], minutes: 20 + i * i * 6})),
    tokens: {
      total: {output, price: '$212'}, cells, teams: byTeam,
      projects: REPOS.map((repo, t) => ({...byTeam[t], name: repo.slice(6)})),
      rates: Object.fromEntries(MODELS),
    },
  };
}

export function diskOf(): Told {
  const cuts = DAYS.flatMap((day, d) => REPOS.slice(0, 2).map((repo, r) => ({
    day, host: 'laptop', repo, swept: false, bytes: (6 + ((d + r) % 4) * 3) * 1e9, cleanups: 1, largest: 6e9,
  })));
  const total = cuts.reduce((n, c) => n + c.bytes, 0);
  return {since: `${DAYS[0]}T09:00:00Z`, cleanups: cuts.length, measured: {since: `${DAYS[0]}T09:00:00Z`, total, cleanups: cuts.length, per_cleanup: total / cuts.length, days: 7, per_day: total / 7, cuts}};
}

const week = {
  days: 7, tasks: 84, without_card: 76, settled: {all: 21, apart: 13}, sent_back: {all: 52, apart: 6}, hung: {all: 9, apart: 4},
  handed: 11, closed: 38, folders: 35, goals_reached: 1, decisions: {product: 12, unnamed: 7}, tokens: 17_100_000, merged: 299, asked: 34,
  saved: {lines: [{what: 'task', n: 76, each: 2}, {what: 'question', n: 13, each: 2}, {what: 'sent_back', n: 6, each: 2}, {what: 'hung', n: 4, each: 1}], minutes: 194},
};
export const didOf = (): Did => ({since: {merges: '2026-03-01'}, kinds: {
  goals_open: 2,
  since: {log: '2026-01-04', tasks: '2026-01-05', cards: '2026-02-25', settled: '2026-03-02', sent_back: '2026-01-05', hung: '2026-01-05', handed: '2026-01-05', closed: '2026-01-05', folders: '2026-03-03', decisions: '2026-01-05', tokens: '2026-01-05'},
  periods: [
    week,
    {...week, days: 30, tasks: 310, without_card: 290, merged: 1240, asked: 150, tokens: 70_000_000},
    {...week, days: undefined, tasks: 702, without_card: 650, merged: 2810, asked: 390, tokens: 151_000_000},
  ],
}});

const TITLES = ['Scale the servings of a recipe', 'Offline recipes', 'Print a recipe on one page', 'The grocery list by aisle', 'Import a recipe from a photo'];
const LONG = 'The two importers read the same file twice, and the second one wins. Three ways to mend it, cheapest first: keep the first, compare the dates, or ask the cook which of the two to keep, once for each recipe.';
/** The rows of each list, as many as `didOf` counts. */
const ROWS: Record<List, NameRow[]> = {
  goals_reached: [{id: 'goal:p-1', at: at('2026-03-20', 3), project: 'recipes-app', by: 'app-lead', text: 'A cook can use every recipe without a connection'}],
  goals_open: ['Nobody types a recipe twice', LONG].map((text, i) => ({id: `goal:o-${i}`, at: at('2026-03-12', i), project: 'recipes-app', by: TEAMS[i], text})),
  decisions: many(12, i => ({id: `d-${i}`, text: i ? 'Ship the grocery list before the meal planner?' : `Two pictures of the grocery list. ${LONG}`, said: i ? 'Yes, as shown' : LONG})),
  tasks: many(84, i => ({id: `task:recipes-app/${i + 1}`, text: `${TITLES[i % 5]}, part ${i + 1}`, url: `https://github.com/ladle/recipes-app/issues/${i + 1}`, ...(i % 10 === 9 ? {asked_you: true} : {})})),
  reports: many(5, i => ({id: `task:recipes-app/look-${i}`, text: `${TITLES[i]}: a look at how others do it`, said: LONG})),
  folders: many(35, i => ({id: `recipes-${i + 1}`, ...(i % 4 === 3 ? {} : {bytes: (1 + (i % 5)) * 7e8})})),
  changes: fieldOf().changes.map(c => ({id: `${c.repo}#${c.pr}`, at: c.at, project: c.repo.slice(6), text: c.title})).reverse(),
  sent_back: fieldOf().changes.filter(c => c.sent_back).map(c => ({id: `${c.repo}#${c.pr}`, at: c.at, project: c.repo.slice(6), text: c.title})).reverse(),
  tokens: fieldOf().firsts.map((f, i) => ({id: `task:${f.task}`, at: `${TODAY}T00:00:00Z`, project: 'pantry', text: i ? f.title : LONG, tokens: 2_400_000 - 40_000 * i, price: i === 1 ? undefined : '$12.40'})),
  settled: many(21, i => ({id: `s-${i}`, text: i ? 'Which of the two importers stays?' : LONG, said: i % 2 ? 'The newer one.' : LONG, by: 'importer', answered_by: 'app-lead'})),
};
function many(n: number, row: (i: number) => Partial<NameRow> & {id: string}): NameRow[] {
  return Array.from({length: n}, (_, i) => ({at: at(DAYS[6 - (i % 7)], i), project: 'recipes-app', ...row(i)})).sort((a, b) => b.at.localeCompare(a.at));
}
/** `GET /did/names`: the newest three of each list, or `list` alone, whole. */
export function namesOf(list?: string | null): Names {
  const lists = Object.entries(ROWS).filter(([name]) => !list || name === list);
  return {from: DAYS[0], lists: Object.fromEntries(lists.map(([name, rows]) => [name, {n: rows.length, rows: list ? rows : rows.slice(0, 3)}]))};
}
export const sentBackOf = (): SentBack => [
  {at: `${TODAY}T08:10:00Z`, by: 'app-lead', text: '1. A recipe for 0 people divides by zero.\n2. Half an egg is shown as 0.5.'},
  {at: `${TODAY}T09:20:00Z`, by: 'app-lead', text: 'The egg is right now, the zero is not.'},
];
