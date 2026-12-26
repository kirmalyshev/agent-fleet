// A project's work that is under no goal (#2166).
import {useEffect, useRef} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Card} from '@astryxdesign/core/Card';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {VStack} from '@astryxdesign/core/Layout';
import {List} from '@astryxdesign/core/List';
import {Skeleton} from '@astryxdesign/core/Skeleton';
import {Heading, Text} from '@astryxdesign/core/Text';
import {GOAL_PATHS, type NoGoal} from '../goals.ts';
import {plural} from '../goalsView.ts';
import type {Mark} from '../StateMark.tsx';
import {isSettled, useAsked} from '../useAsked.ts';
import {PutUnder} from './GoalActs.tsx';
import {Crumb, TaskRow} from './goalParts.tsx';

const MARKS = {blocked: ['stuck', 'blocked'], working: ['working', 'in work'], todo: ['idle', 'not started'], done: ['done', 'done']} as const satisfies Record<string, readonly [Mark, string]>;

export function WorkWithNoGoal({project, token, now}: {project: string; token: string; now: number}) {
  const {isMobile} = useAppShellMobile();
  const path = GOAL_PATHS.noGoal(project);
  const none = useAsked<NoGoal>(path, token, 3000);
  const top = useRef<HTMLDivElement>(null);
  const isDrawn = none !== null;
  useEffect(() => {
    if (isDrawn) top.current?.focus();
  }, [isDrawn]);
  // The goals of this project first.
  const goals = [...(none?.goals ?? [])].sort((a, b) => Number(b.project === project) - Number(a.project === project));
  return (
    <VStack gap={4}>
      <VStack gap={3}>
        <Crumb project={project} />
        <VStack gap={1}>
          <div ref={top} tabIndex={-1} style={{outline: 'none'}}>
            <Heading level={isMobile ? 2 : 1} accessibilityLevel={1}>Work with no goal</Heading>
          </div>
          {none && <Text color="secondary" display="block">{`${plural(none.tasks.length, 'open task')}. Nothing is wrong with them: small fixes often need no goal.`}</Text>}
        </VStack>
      </VStack>
      {!none ? (
        isSettled(path, token) ? <EmptyState headingLevel={2} title="No work to show" description="The hub did not give it. Asking again." /> : [0, 1, 2].map(i => <Skeleton key={i} height={20} width="100%" index={i} />)
      ) : none.tasks.length > 0 && (
        <Card padding={0}>
          <List hasDividers density="balanced">
            {none.tasks.map(t => <TaskRow key={t.id} t={t} mark={MARKS[t.kind][0]} says={MARKS[t.kind][1]} paneOf={() => null} now={now} isTimeOff act={<PutUnder task={t} goals={goals} token={token} />} />)}
          </List>
        </Card>
      )}
    </VStack>
  );
}
