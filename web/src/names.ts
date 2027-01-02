// What the fleet did, by name (#2725): the lists under the boxes of the Stats page, out of
// `GET /did/names`. A list with nothing in it is not drawn.
import {dayName, size} from './freed.ts';
import {goalAddress} from './goalsView.ts';
import {webUrl} from './inbox.ts';
import {count} from './tokens.ts';
import type {Period} from './overview.ts';

export type List = 'goals_reached' | 'goals_open' | 'decisions' | 'tasks' | 'reports' | 'folders' | 'changes' | 'sent_back' | 'settled' | 'tokens';
export type NameRow = {
  id: string; at: string; project?: string; text?: string; said?: string; by?: string;
  answered_by?: string; url?: string; bytes?: number; tokens?: number; price?: string; asked_you?: boolean;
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
  /** Before this day no line has a mark: it cannot be known. */
  marksFrom?: string;
  /** Its order, where that is not by time. */
  first?: 'largest';
};

/** The rows of a list before the rest is asked for. */
export const NEWEST = 3;
const n = (value: number) => value.toLocaleString('en');
/** In UTC, as the days are counted. */
const when = (at: string, today: string) => `${at.slice(0, 10) === today ? 'Today' : dayName(at.slice(0, 10), false)} ${at.slice(11, 16)}`;
const joined = (...parts: (string | undefined | false)[]) => parts.filter(Boolean).join(' · ');

/** One row of the hub's as a line. */
export function lineOf(list: List, row: NameRow, today: string, marksFrom = ''): Line {
  const key = `${row.id} ${row.at}`;
  const at = when(row.at, today);
  const name = row.text ?? row.id;
  // An agent wrote it: only a web address becomes a link.
  const href = webUrl(row.url) ? row.url : undefined;
  switch (list) {
    case 'goals_open': return {key, name, href: goalAddress(row.id), about: joined(row.by && `${row.by} leads it`, `since ${dayName(row.at.slice(0, 10), false)}`)};
    case 'goals_reached': return {key, name, href: goalAddress(row.id), about: joined(at, row.project)};
    case 'decisions': return {key, name: row.text ?? 'A question whose text is no longer kept', about: joined(at, row.project), said: row.said && `Your answer: ${row.said}`};
    case 'tasks': return {key, name, href, mark: row.asked_you && row.at.slice(0, 10) >= marksFrom ? 'asked you' : undefined, about: joined(at, row.project)};
    case 'reports': return {key, name, href, about: joined(at, row.project), said: row.said && `Report: ${row.said}`};
    case 'tokens': return {key, name, href, about: joined(`${count(row.tokens ?? 0)}${row.price ? `, ${row.price}` : ''}`, row.project)};
    case 'folders': return {key, name: row.id, about: joined(at, row.project, row.bytes !== undefined && size(row.bytes))};
    case 'changes': case 'sent_back': {
      const [repo, pr] = row.id.split('#');
      return {
        key, name: row.text ?? `${row.project ?? repo} #${pr}`, href: `https://github.com/${repo}/pull/${pr}`, about: joined(at, row.project),
        why: list === 'sent_back' ? `/did/sent-back?repo=${encodeURIComponent(repo)}&pr=${pr}` : undefined,
      };
    }
    case 'settled': return {
      key, name: row.text ?? 'A question whose text is no longer kept',
      about: joined(at, `${row.by ?? 'an agent'} asked, ${row.answered_by ?? 'another'} answered`), said: row.said && `Answer: ${row.said}`,
    };
  }
}

/** The tasks most tokens were written for, for the view of the tokens. `isAll`: of more days than the squares above it. */
export function mostOf(names: Names | null, today: string, isAll = false): Kind | null {
  const of = names?.lists.tokens;
  if (!of) return null;
  return {
    id: 'most', title: `The tasks that wrote the most tokens${isAll ? ', of all days' : ''}`, n: of.n, lines: of.rows.map(row => lineOf('tokens', row, today)),
    all: `All ${n(of.n)} tasks`, ask: of.n > of.rows.length ? 'tokens' : undefined, first: 'largest',
  };
}

/** The lists in their order. `period`: of the same days, for how many tasks asked the person; `marksFrom`: the day
 * from which that is known, where the period begins before it. */
export function kindsOf(names: Names, today: string, period?: Period, marksFrom?: string): Kind[] {
  const hub = (list: List, id: string, title: string, all: string, isPart?: boolean): Kind | false => {
    const of = names.lists[list];
    return !!of && {id, title, isPart, n: of.n, lines: of.rows.map(row => lineOf(list, row, today, marksFrom)), all, marksFrom, ask: of.n > of.rows.length ? list : undefined};
  };
  const {goals_reached, goals_open, tasks, reports, changes, sent_back} = names.lists;
  const asked = period && !marksFrom ? period.tasks - period.without_card : 0;
  const finished = hub('tasks', 'tasks', tasks?.n === 1 ? 'Task finished' : 'Tasks finished', `All ${n(tasks?.n ?? 0)} tasks finished`);
  const kinds: (Kind | false)[] = [
    hub('goals_reached', 'goals', 'Goals reached', `All ${n(goals_reached?.n ?? 0)} goals reached`),
    hub('goals_open', goals_reached ? 'goals-open' : 'goals', goals_reached ? `${n(goals_open?.n ?? 0)} still open` : 'Goals, still open', `All ${n(goals_open?.n ?? 0)} goals${goals_reached ? ' still open' : ''}`, !!goals_reached),
    hub('decisions', 'decisions', 'Your decisions', `All ${n(names.lists.decisions?.n ?? 0)} decisions`),
    finished && {...finished, marked: finished.ask && asked > 0 ? `The ${n(asked)} that asked you` : undefined},
    hub('reports', 'reports', `${n(reports?.n ?? 0)} of them ended with a report, no change seen`, `All ${n(reports?.n ?? 0)} tasks and their reports`, !!finished),
    hub('changes', 'changes', 'Changes merged', `All ${n(changes?.n ?? 0)} changes`),
    hub('sent_back', 'back', `${n(sent_back?.n ?? 0)} of them first sent back by another agent`, `All ${n(sent_back?.n ?? 0)} sent back`, true),
    hub('folders', 'folders', 'Agents’ folders cleaned up', `All ${n(names.lists.folders?.n ?? 0)} agents’ folders cleaned up`),
    hub('settled', 'settled', 'Questions settled by agents, not by you', `All ${n(names.lists.settled?.n ?? 0)} questions and their answers`),
  ];
  return kinds.filter(kind => !!kind);
}
