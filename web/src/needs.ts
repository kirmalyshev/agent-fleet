// What needs the person, over all goals (#3299): the Inbox's open questions and what goals ask
// themselves, one line each. No DOM here. The hub says what waits; this only puts it in lines.
import {folded, type Answer} from './answers.ts';
import type {Board} from './board.ts';
import type {GoalName, GoalPage, InboxWait, Pull} from './goals.ts';
import {headingOf, inboxOrder, type Item} from './inbox.ts';

type Of = {
  key: string;
  /** What is asked, in one line. */
  ask: string;
  goal?: GoalName;
  /** Absent while it is not known. */
  since?: string;
};
export type Need = Of &
  (
    | {is: 'question'; item: Item; /** Pressed here or elsewhere: it needs nobody, and Undo may still work. */ isAnswered: boolean; /** The hub did not take the press: the card has why, and the way to send it again. */ isNotSent: boolean}
    /** The goal's own question; its page has the words. */
    | {is: 'close' | 'change'}
    /** A wait on the person that no press of this page ends. */
    | {is: 'wait'; pr?: Pull; isStage: boolean}
  );

/** As `isStageWait`: the goal's page has the questions and the summary, with their buttons. */
type StageWait = (what: string) => boolean;

function ofGoal(wait: InboxWait, page: GoalPage | null, isStageWait: StageWait): Need {
  const {goal} = wait;
  if (wait.kind === 'wait') {
    const {what, pr, since} = wait;
    return {is: 'wait', key: `wait ${goal.id} ${since} ${what}`, ask: pr ? `Look at PR #${pr.number}: ${what}` : what, goal, since, pr, isStage: isStageWait(what)};
  }
  if (wait.kind === 'close') return {is: 'close', key: `close ${goal.id}`, ask: 'Close this goal as reached?', goal, since: page?.closing?.at};
  const diff = page?.change?.diff;
  return {is: 'change', key: `change ${goal.id}`, ask: diff?.known && !diff.text ? 'Change when this goal counts as reached?' : 'Change the words of this goal?', goal, since: page?.change?.at};
}

/** The goals whose own page says since when they ask, and what. */
export const asking = (board: Board): string[] => [...new Set((board.goals?.waiting ?? []).filter(w => w.kind !== 'wait').map(w => w.goal.id))];

/** `open`: the line with its card drawn. It stays when its question is answered, as Undo is on it. */
export function needsOf(board: Board, {pages, mine, open, isStageWait}: {pages: Readonly<Record<string, GoalPage | null>>; mine: Readonly<Record<string, Answer>>; open?: string; isStageWait: StageWait}): Need[] {
  const {now, later, gone} = inboxOrder((board.inbox ?? []).filter(i => (!i.answer && !i.isKept) || i.id === open));
  return [
    ...(board.goals?.waiting ?? []).map(w => ofGoal(w, pages[w.goal.id] ?? null, isStageWait)),
    ...[...now, ...later, ...gone].map((item): Need => ({
      is: 'question',
      key: item.id,
      ask: headingOf(item.id, item.ask, board.state.tasks),
      goal: item.goal ?? undefined,
      since: item.ask.since,
      item,
      // A kept one was answered and is long over at the hub: the Inbox counts none of them either.
      isAnswered: !!item.answer || !!item.isKept || !!folded(item, mine[item.id]),
      isNotSent: mine[item.id]?.phase === 'failed',
    })),
  ];
}

export const needsPerson = (need: Need) => need.is !== 'question' || !need.isAnswered;

/** "since today", "since 30 December": a day of the reader's own zone. */
export function sinceDay(at: string, now: number): string {
  const date = new Date(at);
  const isToday = date.toDateString() === new Date(now).toDateString();
  return `since ${isToday ? 'today' : date.toLocaleDateString('en-GB', {day: 'numeric', month: 'long'})}`;
}
