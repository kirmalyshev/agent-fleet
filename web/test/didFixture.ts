// What `GET /did` answers for an invented team with a recipes app. Every name, date and number
// here is made up.
import type {Did} from '../src/did.ts';

export const TODAY = '2026-03-22';
const DAY_MS = 86_400_000;
const back = (n: number) => new Date(Date.parse(TODAY) - n * DAY_MS).toISOString().slice(0, 10);
const REPOS = ['cook/recipes-app', 'cook/recipes-server', 'cook/recipes-web', 'cook/recipes-docs'];
const LEADS = ['app-lead', 'server-lead', 'web-lead', 'docs-lead'].map(name => `agent:studio/recipes/${name}`);

export function didOfDays(days = 90): Did {
  let pr = 0;
  const all = Array.from({length: days}, (_, i) => days - 1 - i);
  const prs = all.flatMap(ago => REPOS.flatMap((repo, r) => {
    const n = Math.round([2, 1.3, 0.7, 0.3][r] * (1 + Math.sin(ago * (r + 2) * 1.7)) * (ago % 7 > 4 ? 0.3 : 1));
    return Array.from({length: n}, (_, i) => {
      pr += 1;
      return {repo, pr, merged: back(ago), ready_min: 12 + ((pr * 37) % 90) + (i ? 300 : 0), reviewed: back(ago), sent_back: pr % 3 === 0};
    });
  }));
  return {
    today: TODAY,
    since: {merges: back(days - 1), reviews: back(days - 1), asked_operator: back(days - 1), asked_leads: back(days - 1), waiting: back(days - 1)},
    prs,
    answers: {open: 2, days: all.map(ago => ({day: back(ago), answered: ago < 7 ? 3 : 2, back: ago % 2}))},
    questions: all.filter(ago => ago % 3 === 0).flatMap(ago => [
      ...LEADS.map((lead, i) => ({day: back(ago), lead, n: [7, 4, 2, 1][i]})),
      {day: back(ago), lead: null, n: 2},
    ]),
    waits: all.flatMap(ago => ([['operator', false, 2500], ['lead', false, 7400], ['ci', false, 900], ['unknown', false, 3600], ['unknown', true, 9000]] as const)
      .map(([on, lead, seconds]) => ({day: back(ago), on, lead, seconds}))),
  };
}
