// The pages beside a goal (#2166): its history, the work of a project that has no goal, and the
// goals that are reached. Each is asked of the hub when it is opened.
import {useState} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {Divider} from '@astryxdesign/core/Divider';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {Icon} from '@astryxdesign/core/Icon';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {List, ListItem} from '@astryxdesign/core/List';
import {Skeleton} from '@astryxdesign/core/Skeleton';
import {Heading, Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import {ChevronDown, ChevronRight, ChevronUp} from 'lucide-react';
import {GOAL_PATHS, type GoalProject, type History, type NoGoal, type Reached} from '../goals.ts';
import {day, dayTime, goalAddress, plural, short} from '../goalsView.ts';
import {usePanes} from '../OpenPane.tsx';
import {isSettled, useAsked} from '../useAsked.ts';
import {useGrowing} from '../useGrowing.ts';
import {CompareWords, PutUnder, TakeAgain} from './GoalActs.tsx';
import {Crumb, Dim, TaskRow, Words} from './goalParts.tsx';

/** While the hub has not said, and when it does not. */
function Asking({path, token, what}: {path: string; token: string; what: string}) {
  if (isSettled(path, token)) return <EmptyState headingLevel={2} title={`No ${what} to show`} description="The hub did not give it. Asking again." />;
  return <>{[0, 1, 2].map(i => <Skeleton key={i} height={20} width="100%" index={i} />)}</>;
}

export function HistoryPage({id, project, token}: {id: string; project?: string; token: string}) {
  const {isMobile} = useAppShellMobile();
  const path = GOAL_PATHS.history(id);
  const history = useAsked<History>(path, token, 3000);
  const [take, setTake] = useState<number | null>(null);
  const now = history?.versions[0]?.version ?? 0;
  const taken = history?.versions.find(v => v.version === take);
  return (
    <VStack gap={4}>
      <Crumb project={project} goal={id} />
      <VStack gap={1}>
        <Heading level={1}>History</Heading>
        {history && <Text color="secondary" display="block" wordBreak="break-word">{history.text}</Text>}
      </VStack>
      {!history && <Asking path={path} token={token} what="history" />}
      {history?.versions.map(v => (
        <Card key={v.version} padding={4}>
          <VStack gap={3}>
            <HStack gap={3} vAlign="center" hAlign="between" wrap="wrap">
              <HStack gap={2} vAlign="center">
                <Heading level={3} accessibilityLevel={2}>{`Version ${v.version}`}</Heading>
                {v.version === now && <Token size="sm" color="green" label="Current" />}
              </HStack>
              {v.again && <Button size={isMobile ? 'md' : 'sm'} variant="secondary" label="Take this one again" onClick={() => setTake(v.version)} />}
            </HStack>
            <VStack gap={0.5}>
              <Words>{`${v.how === 'written' ? 'Written' : 'Changed'} by ${short(v.by)}${v.accepted ? ', you said yes' : ''} · ${dayTime(v.at)}`}</Words>
              <Text display="block" color="secondary">{`Tasks done for it: ${v.done}`}</Text>
              {v.why && <Words><b>Why: </b>{v.why}</Words>}
            </VStack>
            {v.diff ? <CompareWords diff={v.diff} labels={['Was', 'Now']} /> : (
              <VStack gap={2}>
                <Words><b>The goal: </b>{v.text}</Words>
                {v.known && <Words><b>Reached when: </b>{v.known}</Words>}
              </VStack>
            )}
          </VStack>
        </Card>
      ))}
      {taken?.again && <TakeAgain goal={id} version={taken.version} current={now} diff={taken.again} token={token} onClose={() => setTake(null)} />}
    </VStack>
  );
}

export function NoGoalPage({project, token, now}: {project: string; token: string; now: number}) {
  const path = GOAL_PATHS.noGoal(project);
  const data = useAsked<NoGoal>(path, token, 3000);
  const drawn = useGrowing(data?.tasks.length ?? 0);
  const paneOf = usePanes(token, false);
  const {isMobile} = useAppShellMobile();
  return (
    <VStack gap={4}>
      <Crumb project={project} />
      <VStack gap={1}>
        <Heading level={1}>Work with no goal</Heading>
        {data && data.tasks.length > 0 && <Text color="secondary">{`${plural(data.tasks.length, 'open task')}. Nothing is wrong with them: small fixes often need no goal.`}</Text>}
      </VStack>
      {!data && <Asking path={path} token={token} what="work" />}
      {data && !data.tasks.length && <EmptyState headingLevel={2} isCompact title="No work without a goal" description="Every open task here is part of a goal." />}
      {data && data.tasks.length > 0 && (
        <Card padding={0}>
          <List hasDividers density="spacious">
            {data.tasks.slice(0, drawn).map(t => {
              const mark = t.kind === 'blocked' ? 'stuck' : t.kind === 'working' ? 'working' : 'idle';
              const says = t.kind === 'blocked' ? 'blocked' : t.kind === 'working' ? 'in work' : 'not started';
              const put = <PutUnder task={t} project={project} goals={data.goals} token={token} />;
              // The press stands where a task's time does; a phone's row has no room there.
              return <TaskRow key={t.id} t={t} mark={mark} says={says} paneOf={paneOf} now={now} end={isMobile ? undefined : put} under={isMobile ? put : undefined} />;
            })}
          </List>
        </Card>
      )}
    </VStack>
  );
}

function ReachedGoals({project, token}: {project: string; token: string}) {
  const data = useAsked<Reached>(GOAL_PATHS.reached(project), token, 30_000);
  if (!data) return <ListItem label={<Dim>Asking the hub…</Dim>} />;
  return (
    <>
      {data.goals.map(g => (
        <ListItem
          key={g.id}
          href={goalAddress(g.id)}
          label={<Words>{g.text}</Words>}
          description={<Dim>{[g.outcome === 'reached' ? 'Reached' : 'Dropped', day(g.at), g.lead && short(g.lead)].filter(Boolean).join(' · ')}</Dim>}
        />
      ))}
    </>
  );
}

/** The lines at the foot of a project: its work with no goal, and its reached goals, folded. */
export function ProjectFoot({project: {name, noGoal, reached}, token}: {project: GoalProject; token: string}) {
  const {isMobile} = useAppShellMobile();
  const [isOpen, setOpen] = useState(false);
  if (!noGoal.open && !reached) return null;
  const line = (label: string) => <Text color="secondary" display="block" wordBreak="break-word">{label}</Text>;
  return (
    <>
      <Divider />
      <List hasDividers density={isMobile ? 'spacious' : 'compact'}>
      {noGoal.open > 0 && (
        <ListItem href={`#goals/none/${encodeURIComponent(name)}`} label={line(`Work with no goal: ${plural(noGoal.open, 'open task')}${noGoal.working ? `, ${noGoal.working} in work` : ''}`)} endContent={<Icon icon={ChevronRight} color="secondary" size="sm" />} />
      )}
      {reached > 0 && <ListItem onClick={() => setOpen(!isOpen)} label={line(plural(reached, 'goal reached', 'goals reached'))} endContent={<Icon icon={isOpen ? ChevronUp : ChevronDown} color="secondary" size="sm" />} />}
      {isOpen && <ReachedGoals project={name} token={token} />}
      </List>
    </>
  );
}
