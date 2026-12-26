// What a proposed goal shows while "Not a goal" is on its way or held (#2166).
import {useSyncExternalStore} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {HStack} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import {folded} from '../answers.ts';
import {notGoal} from '../goalNo.ts';
import type {GoalRow} from '../goals.ts';
import type {Item} from '../inbox.ts';
import {TimeLeft} from './Inbox.tsx';

/** What is on its way for this goal, this page's press or one the hub holds from another. */
export function useNotAGoal(id: string, row?: Pick<GoalRow, 'notAGoal'>) {
  const mine = useSyncExternalStore(notGoal.subscribe, notGoal.get)[id];
  const item = {id, pending: row?.notAGoal && {...row.notAGoal, answer: '', approve: false}} as unknown as Item;
  return {mine, away: folded(item, mine)};
}

export function NotAGoalLine({id, mine, away, skew}: ReturnType<typeof useNotAGoal> & {id: string; skew: number}) {
  const {isMobile} = useAppShellMobile();
  if (!away) return null;
  const {held, until} = away;
  const isBack = mine?.phase === 'withdrawing';
  return (
    <HStack gap={3} vAlign="center" wrap="wrap" role="status">
      <Text type="supporting" color="secondary">
        {mine?.phase === 'saving' ? 'Saving “Not a goal”…' : isBack ? 'Taking it back…' : 'Not a goal. Its tasks stay, as work with no goal.'}
        {!isBack && mine?.phase !== 'sent' && until && <TimeLeft until={until} skew={skew} />}
        {mine?.error && ` Undo did not reach the hub: ${mine.error}`}
      </Text>
      {held && !isBack && <Button size={isMobile ? 'md' : 'sm'} variant="secondary" label="Undo" onClick={() => notGoal.undo(id, away)} />}
    </HStack>
  );
}
