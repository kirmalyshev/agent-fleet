// The coordinator's and the leads' panes, one at a time over the whole width (#1397).
import {useEffect, useState} from 'react';
import {Button} from '@astryxdesign/core/Button';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {useMediaQuery} from '@astryxdesign/core/hooks';
import {HStack, VStack, StackItem} from '@astryxdesign/core/Layout';
import {TitleStart} from '../StartNew.tsx';
import {Heading, Text} from '@astryxdesign/core/Text';
import {PaneTerm} from '../PaneTerm.tsx';
import {fill, heading, shortName, shownOf, stateOf, type Seat, type Slot} from '../panes.ts';
import {useAsked} from '../useAsked.ts';
import type {TabProps} from './tab.ts';

/** Only the shown pane streams: a row of live terminals at this width could not be read. */
function Shown({slot, token}: {slot: Slot; token: string}) {
  const {seat, isGone, replaced} = slot;
  const why = isGone ? 'It is down or no longer a lead.' : seat.reason;
  return (
    <VStack gap={1} height="100%">
      <HStack gap={2} vAlign="center" wrap="wrap">
        <Heading level={2}>{heading(slot)}</Heading>
        <Text color="secondary">{[seat.domain, stateOf(slot)].filter(Boolean).join(' · ')}</Text>
      </HStack>
      {replaced && <Text type="supporting">{`Replaced: this was ${shortName(replaced)}.`}</Text>}
      {why ? (
        <Text color="secondary">{`No terminal: ${why}`}</Text>
      ) : (
        <div style={{flex: 1, minHeight: 0}}>
          <PaneTerm key={`${seat.agent} ${seat.life}`} agent={seat.agent} token={token} />
        </div>
      )}
    </VStack>
  );
}

export function PanesTab({title, token}: TabProps) {
  const answer = useAsked<{panes: Seat[]}>('/board/panes', token, 3000);
  const [slots, setSlots] = useState<Slot[]>([]);
  const [asked, setAsked] = useState<string | null>(null);
  const [isLimitsOpen, setLimitsOpen] = useState(false);
  useEffect(() => {
    if (answer) setSlots(before => fill(before, answer.panes));
  }, [answer]);
  const shown = shownOf(slots, asked);
  const isNarrow = useMediaQuery('(max-width: 640px)');
  return (
    <VStack gap={3}>
      <HStack gap={3} vAlign="start">
        <StackItem size="fill">
          <VStack gap={1}>
            <Heading level={1}>{title}</Heading>
            {!isNarrow && (
              <HStack gap={2} vAlign="center" wrap="wrap">
                <Text color="secondary">Only panes on the hub’s machine.</Text>
                <Button size="sm" variant="ghost" label="Limits" aria-expanded={isLimitsOpen} onClick={() => setLimitsOpen(!isLimitsOpen)} />
              </HStack>
            )}
            {!isNarrow && isLimitsOpen && (
              <Text color="secondary">
                herdr, tmux and Orca panes; an Orca pane is only its screen, read about once a second. No mouse. History is the recent output, read when you ask. The browser keeps some
                shortcuts, such as Ctrl+W.
              </Text>
            )}
          </VStack>
        </StackItem>
        <TitleStart />
      </HStack>
      {answer && !slots.length && <EmptyState headingLevel={2} title="Nobody to show" description="No root coordinator or domain lead is up." />}
      {shown && (
        <>
          <HStack gap={2} wrap="wrap">
            {slots.map(slot => (
              <Button key={slot.key} size="sm" variant={slot === shown ? 'primary' : 'secondary'} label={`${heading(slot)} · ${stateOf(slot)}`} onClick={() => setAsked(slot.key)} />
            ))}
          </HStack>
          <div style={{height: 'max(calc(100vh - 220px), 420px)'}}>
            <Shown key={shown.key} slot={shown} token={token} />
          </div>
        </>
      )}
    </VStack>
  );
}
