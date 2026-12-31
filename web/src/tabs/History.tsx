// A goal's versions (#2166), newest first, and taking an older one again. The hub says what each
// one changed, and what taking it again would (`goals.ts`).
import {useEffect, useRef, useState} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Skeleton} from '@astryxdesign/core/Skeleton';
import {Heading, Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import {GOAL_PATHS, type GoalPage, type History} from '../goals.ts';
import {dayTime, short} from '../goalsView.ts';
import {isSettled, useAsked} from '../useAsked.ts';
import {CompareWords, Failed, Foot, hasLead, Note, usePress, Window} from './GoalActs.tsx';
import {Crumb, Dim, Words} from './goalParts.tsx';

type Version = History['versions'][number];

function Again({goal, version, current, token, onClose}: {goal: GoalPage; version: Version & {again: NonNullable<Version['again']>}; current: number; token: string; onClose: () => void}) {
  const press = usePress(token);
  const next = current + 1;
  return (
    <Window title={`Take version ${version.version} again?`} onClose={onClose} foot={<><Failed press={press} again={false} /><Foot onClose={onClose} press={press} label={`Make it version ${next}`} onPress={() => void press.send({do: 'again', goal: goal.id, on: current, version: version.version}, onClose)} /></>}>
      <CompareWords diff={version.again} labels={[`Now, version ${current}`, `Then, version ${next}`]} />
      <Note>{`It becomes version ${next}. ${current > 1 ? `Versions 1 to ${current} stay` : 'Version 1 stays'} in the history.${hasLead(goal) ? ' The lead is told.' : ''}`}</Note>
    </Window>
  );
}

export function OneHistory({id, token}: {id: string; token: string}) {
  const {isMobile} = useAppShellMobile();
  const path = GOAL_PATHS.history(id);
  const history = useAsked<History>(path, token, 3000);
  // For the project's name, whether a lead is there to be told, and whether the goal has ended.
  const goalPath = GOAL_PATHS.goal(id);
  const goal = useAsked<GoalPage>(goalPath, token, 3000);
  const [taken, setTaken] = useState<number | null>(null);
  const top = useRef<HTMLDivElement>(null);
  const isDrawn = history !== null && goal !== null;
  useEffect(() => {
    if (isDrawn) top.current?.focus();
  }, [isDrawn]);
  if (!history || !goal) {
    return (
      <VStack gap={4}>
        <Crumb goal={id} />
        {(!history && isSettled(path, token)) || (!goal && isSettled(goalPath, token)) ? (
          <EmptyState headingLevel={1} title="No history to show" description="The hub did not give it. Asking again." />
        ) : (
          [0, 1, 2].map(i => <Skeleton key={i} height={20} width="100%" index={i} />)
        )}
      </VStack>
    );
  }
  const current = history.versions[0]?.version ?? goal.words.version;
  const isEnded = goal.phase === 'reached' || goal.phase === 'dropped';
  const open = history.versions.find(v => v.version === taken);
  return (
    <VStack gap={4}>
      <VStack gap={3}>
        <Crumb project={goal.project} goal={id} />
        <VStack gap={1}>
          <div ref={top} tabIndex={-1} style={{outline: 'none'}}>
            <Heading level={isMobile ? 2 : 1} accessibilityLevel={1}>History</Heading>
          </div>
          <Text color="secondary" display="block" wordBreak="break-word">{history.text}</Text>
        </VStack>
      </VStack>
      {history.versions.map(v => (
        <Card key={v.version} padding={4}>
          <VStack gap={3}>
            <HStack gap={2} vAlign="center" hAlign="between" wrap="wrap">
              <HStack gap={2} vAlign="center">
                <Heading level={3} accessibilityLevel={2}>{`Version ${v.version}`}</Heading>
                {v.version === current && <Token size="sm" color="green" label="Current" />}
              </HStack>
              {v.again && !isEnded && <Button size={isMobile ? 'md' : 'sm'} variant="secondary" label="Take this one again" onClick={() => setTaken(v.version)} />}
            </HStack>
            <VStack gap={0.5}>
              <Words>{`${v.how === 'written' ? 'Written' : 'Changed'} by ${short(v.by)}${v.accepted ? ', you said yes' : ''} · ${dayTime(v.at)}`}</Words>
              {v.done > 0 && <Dim>{`Tasks done for it: ${v.done}`}</Dim>}
              {v.why && <Words><b>Why: </b>{v.why}</Words>}
            </VStack>
            {v.diff ? <CompareWords diff={v.diff} labels={['Was', 'Now']} isChangedOnly /> : (
              <VStack gap={2}>
                <Words><b>The goal: </b>{v.text}</Words>
                {v.known && <Words><b>Reached when: </b>{v.known}</Words>}
              </VStack>
            )}
          </VStack>
        </Card>
      ))}
      {open?.again && <Again goal={goal} version={{...open, again: open.again}} current={current} token={token} onClose={() => setTaken(null)} />}
    </VStack>
  );
}
