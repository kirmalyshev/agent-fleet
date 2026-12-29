// The work agents propose in one project (#2823): what waits for a decision, and what was decided.
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {List, ListItem} from '@astryxdesign/core/List';
import {Skeleton} from '@astryxdesign/core/Skeleton';
import {Heading, Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import {GOAL_PATHS, type Proposals} from '../goals.ts';
import {short, spelled} from '../goalsView.ts';
import {askError, askSoon, isSettled, useAsked} from '../useAsked.ts';
import {Failed, usePress} from './GoalActs.tsx';
import {Crumb, Dim, Words} from './goalParts.tsx';

type Proposal = Proposals['proposals'][number];

const DECIDED = {accepted: ['Accepted', 'blue'], ended: ['Done', 'green'], declined: ['Declined', 'default']} as const;

function Waiting({p, project, writes, token, now}: {p: Proposal; project: string; writes?: boolean; token: string; now: number}) {
  const {isMobile} = useAppShellMobile();
  const press = usePress(token);
  const size = isMobile ? ('lg' as const) : ('sm' as const);
  const decide = (accept: boolean) => void press.send({do: 'proposal', proposal: p.name, accept}, () => askSoon(GOAL_PATHS.proposals(project), token));
  return (
    <Card padding={4}>
      <VStack gap={2}>
        <Text weight="semibold" display="block" wordBreak="break-word">{p.text}</Text>
        {p.gain && <Words><b>Gain: </b>{p.gain}</Words>}
        {p.cost && <Words><b>Cost: </b>{p.cost}</Words>}
        <Dim>{`${short(p.by)}, ${spelled(p.at, now)} ago`}</Dim>
        {writes && (
          <HStack gap={2} wrap="wrap">
            <Button size={size} variant="primary" label="Accept" isDisabled={press.isOff} onClick={() => decide(true)} />
            <Button size={size} variant="secondary" label="Decline" isDisabled={press.isOff} onClick={() => decide(false)} />
          </HStack>
        )}
        <Failed press={press} />
      </VStack>
    </Card>
  );
}

export function ProposalsPage({project, token, now}: {project: string; token: string; now: number}) {
  const {isMobile} = useAppShellMobile();
  const path = GOAL_PATHS.proposals(project);
  const all = useAsked<Proposals>(path, token, 3000);
  const waiting = all?.proposals.filter(p => p.state === 'made') ?? [];
  const decided = all?.proposals.filter(p => p.state !== 'made') ?? [];
  return (
    <VStack gap={4}>
      <Crumb project={isMobile ? project : `${project} / Proposals`} />
      <VStack gap={1}>
        <Heading level={1}>{`Proposals of ${project}`}</Heading>
        <Text color="secondary" display="block">Work an agent suggests. Nothing starts until somebody makes it a goal or a task.</Text>
      </VStack>
      {!all && (isSettled(path, token) ? <EmptyState headingLevel={2} title="No proposals to show" description={`${askError(path, token) ?? 'The hub did not give them'}. Asking again.`} /> : [0, 1, 2].map(i => <Skeleton key={i} height={20} width="100%" index={i} />))}
      {all && <Heading level={2}>{`Waits for a decision ${waiting.length}`}</Heading>}
      {waiting.map(p => <Waiting key={p.name} p={p} project={project} writes={all?.writes} token={token} now={now} />)}
      {decided.length > 0 && (
        <>
          <Heading level={2}>{`Decided ${decided.length}`}</Heading>
          <Card padding={0}>
            <List hasDividers density="balanced">
              {decided.map(p => {
                const [label, color] = DECIDED[p.state as keyof typeof DECIDED];
                const says = p.state === 'accepted' ? 'No outcome yet' : p.says;
                return (
                  <ListItem
                    key={p.name}
                    align="first-line"
                    label={<Text wordBreak="break-word">{p.text}</Text>}
                    description={<VStack gap={1} hAlign="start"><Token size="sm" color={color} label={label} />{says && <Dim>{says}</Dim>}</VStack>}
                  />
                );
              })}
            </List>
          </Card>
        </>
      )}
    </VStack>
  );
}
