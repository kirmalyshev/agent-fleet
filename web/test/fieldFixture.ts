// What `GET /did/field` and `GET /disk` answer for an invented team with a recipes app: the data
// of the tests and of the README's picture (`statsPicture.ts`). Every name and number is made up.
import type {Field, Split} from '../src/field.ts';
import type {Told} from '../src/freed.ts';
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

export function fieldOf(): Field {
  const changes: Field['changes'] = [];
  DAYS.forEach((day, d) => {
    for (let i = 0; i < PER_DAY[d]; i++) {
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
    from: DAYS[0], to: TODAY, since: {changes: '2026-03-01', questions: '2026-03-01', tokens: '2026-03-01'},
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

export const didOf = (): Did => ({kinds: {goals_open: 2, periods: [{
  days: 7, tasks: 84, without_card: 76, settled: {all: 21, apart: 13}, sent_back: {all: 52, apart: 6}, hung: {all: 9, apart: 4},
  handed: 11, closed: 38, folders: 35, goals_reached: 1, decisions: {product: 12, unnamed: 7},
  saved: {lines: [{what: 'task', n: 76, each: 2}, {what: 'question', n: 13, each: 2}, {what: 'sent_back', n: 6, each: 2}, {what: 'hung', n: 4, each: 1}], minutes: 194},
}]}});
