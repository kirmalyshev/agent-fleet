// The lines under a project's goals (#2166): its work with no goal, and what is folded away.
import {useState} from 'react';
import {Icon} from '@astryxdesign/core/Icon';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Divider} from '@astryxdesign/core/Divider';
import {Link} from '@astryxdesign/core/Link';
import {List, ListItem} from '@astryxdesign/core/List';
import {Token} from '@astryxdesign/core/Token';
import {ChevronDown, ChevronRight, ChevronUp} from 'lucide-react';
import {GOAL_PATHS, type GoalProject, type Reached} from '../goals.ts';
import {ago, goalAddress, noGoalAddress, proposalsAddress, plural, short} from '../goalsView.ts';
import {isSettled, useAsked} from '../useAsked.ts';
import {Reopen} from './GoalActs.tsx';
import {Dim, EndedLine, Words} from './goalParts.tsx';

export function ProjectFoot({project, token, now, isNew}: {project: GoalProject; token: string; now: number; /** The hub offers what is new: proposals show. */ isNew?: boolean}) {
  const [isOpen, setOpen] = useState(false);
  const path = GOAL_PATHS.reached(project.name);
  const reached = useAsked<Reached>(path, token, 3000, isOpen);
  const {open, working} = project.noGoal;
  const dropped = project.dropped ?? 0;
  const ended = project.reached + dropped;
  const waiting = (isNew && project.proposals) || 0;
  if (!ended && !open && !waiting) return null;
  const counted = [project.reached && `${plural(project.reached, 'goal')} reached`, dropped && `${plural(dropped, 'goal')} dropped`].filter(Boolean).join(', ');
  return (
    <>
      <Divider />
      <List hasDividers density="balanced">
        {waiting > 0 && (
          <ListItem
            href={proposalsAddress(project.name)}
            label={<Dim>{`${plural(waiting, 'proposal')} ${waiting === 1 ? 'waits' : 'wait'} for a decision`}</Dim>}
            endContent={<Icon icon={ChevronRight} />}
          />
        )}
        {open > 0 && (
          <ListItem
            href={noGoalAddress(project.name)}
            label={<Dim>{`Work with no goal: ${plural(open, 'open task')}${working ? `, ${working} in work` : ''}`}</Dim>}
            endContent={<Icon icon={ChevronRight} />}
          />
        )}
        {ended > 0 && <ListItem
          label={<Dim>{counted}</Dim>}
          aria-expanded={isOpen}
          onClick={() => setOpen(!isOpen)}
          endContent={<Icon icon={isOpen ? ChevronUp : ChevronDown} />}
        />}
        {isOpen && !reached && <ListItem label={<Dim>{isSettled(path, token) ? 'The hub did not give them. Asking again.' : 'Asking the hub…'}</Dim>} />}
        {isOpen && reached?.goals.map(g => (
          <ListItem
            key={g.id}
            align="first-line"
            label={<Words><Link href={goalAddress(g.id)} color="primary">{g.text}</Link></Words>}
            description={
              <VStack gap={1}>
                <HStack gap={2} vAlign="center" wrap="wrap">
                  <Token size="sm" color={g.outcome === 'reached' ? 'green' : 'default'} label={g.outcome === 'reached' ? 'Reached' : 'Dropped'} />
                  <Dim>{[g.lead && short(g.lead), ago(g.at, now)].filter(Boolean).join(' · ')}</Dim>
                  <Reopen goal={g} token={token} />
                </HStack>
                {g.ended && <EndedLine ended={g.ended} />}
              </VStack>
            }
          />
        ))}
      </List>
    </>
  );
}
