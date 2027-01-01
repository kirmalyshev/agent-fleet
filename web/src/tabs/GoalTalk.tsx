// The talk with the lead on a goal's page (#2918): who it is and whether it is at work, what both
// said, and the field.
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Card} from '@astryxdesign/core/Card';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {Heading, Text} from '@astryxdesign/core/Text';
import type {Lead} from '../goals.ts';
import {SayTo} from '../SayTo.tsx';
import {TALL} from './goalParts.tsx';

const short = (agent: string) => agent.split('/').pop() ?? agent;

export function GoalTalk({id, lead, state, pane, token, skew}: {id: string; lead?: Lead; /** "working", "idle": the lead's own. */ state?: string; pane?: string | null; token: string; skew: number}) {
  const {isMobile} = useAppShellMobile();
  const at = lead && !lead.gone ? lead : undefined;
  return (
    <Card padding={isMobile ? 3 : 4}>
      <VStack gap={3} data-goal-talk="">
        <HStack gap={3} vAlign="center" hAlign="between" wrap="wrap">
          <Heading level={isMobile ? 3 : 2}>{at ? 'Talk with the lead' : 'Talk about this goal'}</Heading>
          {at && (
            <Text type="supporting" color="secondary" wordBreak="break-word">
              {`${short(at.agent)} · ${state ?? 'not up'}`}
              {pane && <>{' · '}<Link href={pane} type="supporting" hasUnderline style={isMobile ? TALL : undefined}>Open pane</Link></>}
            </Text>
          )}
        </HStack>
        <SayTo about={{goal: id}} token={token} skew={skew} label={at ? `Write to ${short(at.agent)}` : 'Write about this goal'} />
      </VStack>
    </Card>
  );
}
