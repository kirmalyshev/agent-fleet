// The goal a task is under (#2918), from the task's own field: the way from a task to its goal.
import {Link} from '@astryxdesign/core/Link';
import {Text} from '@astryxdesign/core/Text';
import type {Board} from './board.ts';
import {goalAddress} from './goalsView.ts';

export function ForGoal({task, board}: {task?: {goal?: {goal: string} | null} | null; board: Board}) {
  const id = task?.goal?.goal;
  if (!id || !board.goals) return null;
  // The board lists the goals that have not ended.
  const words = board.goals.rows.find(r => r.id === id)?.text ?? 'an ended goal';
  return (
    <Text type="supporting" color="secondary" display="block" wordBreak="break-word" maxLines={2}>
      {'For: '}
      <Link href={goalAddress(id)} type="supporting" hasUnderline>{words}</Link>
    </Text>
  );
}

/** The goals `agent` leads that have not ended: what a lead with no task is there for. */
export const LedGoals = ({agent, board}: {agent: string; board: Board}) =>
  board.goals?.rows.filter(r => r.lead?.agent === agent).map(r => (
    <Text key={r.id} type="supporting" color="secondary" display="block" wordBreak="break-word" maxLines={2}>
      {'Leads: '}
      <Link href={goalAddress(r.id)} type="supporting" hasUnderline>{r.text}</Link>
    </Text>
  ));
