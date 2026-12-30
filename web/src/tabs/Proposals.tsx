// The work agents propose in one project (#2823): what waits for a decision, and what was decided.
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Card} from '@astryxdesign/core/Card';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {List, ListItem} from '@astryxdesign/core/List';
import {Skeleton} from '@astryxdesign/core/Skeleton';
import {Heading, Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import {GOAL_PATHS, type Proposals} from '../goals.ts';
import {goalAddress} from '../goalsView.ts';
import {usePanes} from '../OpenPane.tsx';
import {askError, isSettled, useAsked} from '../useAsked.ts';
import {Crumb, Dim} from './goalParts.tsx';
import {SuggestionCard, useHeld} from './Suggested.tsx';

const DECIDED = {accepted: ['Accepted', 'blue'], ended: ['Done', 'green'], declined: ['Not started', 'default']} as const;

export function ProposalsPage({project, token, now}: {project: string; token: string; now: number}) {
  const {isMobile} = useAppShellMobile();
  const path = GOAL_PATHS.proposals(project);
  const all = useAsked<Proposals>(path, token, 3000);
  const made = all?.proposals.filter(p => p.state === 'made') ?? [];
  const {shown, has, hold, release} = useHeld(made.map(p => ({...p, project})));
  const paneOf = usePanes(token, shown.length > 0);
  // One pressed here stays where it was pressed, not among the decided.
  const decided = all?.proposals.filter(p => p.state !== 'made' && !has(p.name)) ?? [];
  return (
    <VStack gap={4}>
      <Crumb project={isMobile ? project : `${project} / Proposals`} />
      <Heading level={1}>{`Proposals of ${project}`}</Heading>
      {!all && (isSettled(path, token) ? <EmptyState headingLevel={2} title="No proposals to show" description={`${askError(path, token) ?? 'The hub did not give them'}. Asking again.`} /> : [0, 1, 2].map(i => <Skeleton key={i} height={20} width="100%" index={i} />))}
      {all && <Heading level={2}>{`Waits for a decision ${made.length}`}</Heading>}
      {shown.map(({p, done}) => <SuggestionCard key={p.name} p={p} done={done} writes={all?.writes} token={token} now={now} pane={paneOf(p.by)} hold={hold} release={release} />)}
      {decided.length > 0 && (
        <>
          <Heading level={2}>{`Decided ${decided.length}`}</Heading>
          <Card padding={0}>
            <List hasDividers density="balanced">
              {decided.map(p => {
                const [label, color] = DECIDED[p.state as keyof typeof DECIDED];
                // One the command line accepted with no goal was not started.
                const word = p.state === 'accepted' && p.goal ? 'Started' : label;
                return (
                  <ListItem
                    key={p.name}
                    align="first-line"
                    label={<Text wordBreak="break-word">{p.goal ? <Link href={goalAddress(p.goal)} hasUnderline>{p.text}</Link> : p.text}</Text>}
                    description={<VStack gap={1} hAlign="start"><Token size="sm" color={color} label={word} />{p.says && <Dim>{p.says}</Dim>}</VStack>}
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
