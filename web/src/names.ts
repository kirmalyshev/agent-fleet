// What the fleet did, by name (#2725): the lists under the boxes of the Stats page, out of
// `GET /did/names` and the changes of `GET /did/field`. A list with nothing in it is not drawn.
import type {Field} from './field.ts';
import {dayName, size} from './freed.ts';
import {goalAddress} from './goalsView.ts';
import {webUrl} from './inbox.ts';
import type {Period} from './overview.ts';

export type List = 'goals_reached' | 'goals_open' | 'decisions' | 'tasks' | 'reports' | 'folders' | 'settled';
export type NameRow = {
  id: string; at: string; project?: string; text?: string; said?: string; by?: string;
  answered_by?: string; url?: string; bytes?: number; asked_you?: boolean;
};
export type Names = {from?: string; lists: Partial<Record<List, {n: number; rows: NameRow[]}>>};
/** `GET /did/sent-back`. */
export type SentBack = {at: string; by: string; text: string}[];

/** `why`: the address of the messages that sent this change back. */
export type Line = {key: string; name: string; href?: string; mark?: string; about: string; said?: string; why?: string};
/** `ask`: the list the hub has the rest of; without it `lines` are all there are. */
export type Kind = {
  id: string; title: string; isPart?: boolean; n: number; lines: Line[]; all: string; ask?: List;
  /** A second way in: only the lines with a mark. */
  marked?: string;
};

/** The rows of a list before the rest is asked for. */
export const NEWEST = 3;
const n = (value: number) => value.toLocaleString('en');
/** In UTC, as the days are counted. */
const when = (at: string, today: string) => `${at.slice(0, 10) === today ? 'Today' : dayName(at.slice(0, 10), false)} ${at.slice(11, 16)}`;
const joined = (...parts: (string | undefined | false)[]) => parts.filter(Boolean).join(' · ');

/** One row of the hub's as a line. */
export function lineOf(list: List, row: NameRow, today: string): Line {
  const key = `${row.id} ${row.at}`;
  const at = when(row.at, today);
  const name = row.text ?? row.id;
  // An agent wrote it: only a web address becomes a link.
  const href = webUrl(row.url) ? row.url : undefined;
  switch (list) {
    case 'goals_open': return {key, name, href: goalAddress(row.id), about: joined(row.by && `${row.by} leads it`, `since ${dayName(row.at.slice(0, 10), false)}`)};
    case 'goals_reached': return {key, name, href: goalAddress(row.id), about: joined(at, row.project)};
    case 'decisions': return {key, name: row.text ?? 'A question whose text is no longer kept', about: joined(at, row.project), said: row.said && `Your answer: ${row.said}`};
    case 'tasks': return {key, name, href, mark: row.asked_you ? 'asked you' : undefined, about: joined(at, row.project)};
    case 'reports': return {key, name, href, about: joined(at, row.project), said: row.said && `Report: ${row.said}`};
    case 'folders': return {key, name: row.id, about: joined(at, row.project, row.bytes !== undefined && size(row.bytes))};
    case 'settled': return {
      key, name: row.text ?? 'A question whose text is no longer kept',
      about: joined(at, `${row.by ?? 'an agent'} asked, ${row.answered_by ?? 'another'} answered`), said: row.said && `Answer: ${row.said}`,
    };
  }
}

function changesOf(changes: Field['changes'], today: string, isBack: boolean): Line[] {
  return [...changes].sort((a, b) => b.at.localeCompare(a.at)).map(c => {
    const project = c.repo.slice(c.repo.indexOf('/') + 1);
    return {
      key: `${c.repo}#${c.pr}`, name: c.title ?? `${project} #${c.pr}`, href: `https://github.com/${c.repo}/pull/${c.pr}`, about: joined(when(c.at, today), project),
      why: isBack ? `/did/sent-back?repo=${encodeURIComponent(c.repo)}&pr=${c.pr}` : undefined,
    };
  });
}

/** The lists in their order. `period`: of the same days, for how many tasks asked the person. */
export function kindsOf(names: Names, field: Field, period?: Period): Kind[] {
  const today = field.to;
  const hub = (list: List, id: string, title: string, all: string, isPart?: boolean): Kind | false => {
    const of = names.lists[list];
    return !!of && {id, title, isPart, n: of.n, lines: of.rows.map(row => lineOf(list, row, today)), all, ask: of.n > of.rows.length ? list : undefined};
  };
  const own = (id: string, title: string, lines: Line[], total: number, all: string, isPart?: boolean): Kind | false =>
    lines.length > 0 && {id, title, isPart, n: total, lines, all};
  const {goals_reached, goals_open, tasks, reports} = names.lists;
  const asked = period ? period.tasks - period.without_card : 0;
  const finished = hub('tasks', 'tasks', tasks?.n === 1 ? 'Task finished' : 'Tasks finished', `All ${n(tasks?.n ?? 0)} tasks finished`);
  const back = changesOf(field.changes.filter(c => c.sent_back), today, true);
  const kinds: (Kind | false)[] = [
    hub('goals_reached', 'goals', 'Goals reached', `All ${n(goals_reached?.n ?? 0)} goals reached`),
    hub('goals_open', goals_reached ? 'goals-open' : 'goals', goals_reached ? `${n(goals_open?.n ?? 0)} still open` : 'Goals, still open', `All ${n(goals_open?.n ?? 0)} goals${goals_reached ? ' still open' : ''}`, !!goals_reached),
    hub('decisions', 'decisions', 'Your decisions', `All ${n(names.lists.decisions?.n ?? 0)} decisions`),
    finished && {...finished, marked: finished.ask && asked > 0 ? `The ${n(asked)} that asked you` : undefined},
    hub('reports', 'reports', `${n(reports?.n ?? 0)} of them ended with a report, not a change`, `All ${n(reports?.n ?? 0)} tasks and their reports`, !!finished),
    own('changes', 'Changes merged', changesOf(field.changes, today, false), field.changes.length + (field.left_out?.changes ?? 0), `All ${n(field.changes.length)} changes`),
    own('back', `${n(back.length)} of them first sent back by another agent`, back, back.length, `All ${n(back.length)} sent back`, true),
    hub('folders', 'folders', 'Agents’ folders cleaned up', `All ${n(names.lists.folders?.n ?? 0)} agents’ folders cleaned up`),
    hub('settled', 'settled', 'Questions settled by agents, not by you', `All ${n(names.lists.settled?.n ?? 0)} questions and their answers`),
  ];
  return kinds.filter(kind => !!kind);
}
