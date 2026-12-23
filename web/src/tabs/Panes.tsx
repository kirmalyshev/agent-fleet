// The coordinator's pane, large, and the domain leads' beside it (#1397).
import {useEffect, useState} from 'react';
import {Button} from '@astryxdesign/core/Button';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Heading, Text} from '@astryxdesign/core/Text';
import {Name} from '../Name.tsx';
import {PaneTerm} from '../PaneTerm.tsx';
import {fill, largeOf, type Seat, type Slot} from '../panes.ts';
import {useAsked} from '../useAsked.ts';
import type {TabProps} from './tab.ts';

const NARROW = '(max-width: 900px)';

function useNarrow() {
  const [isNarrow, setNarrow] = useState(() => matchMedia(NARROW).matches);
  useEffect(() => {
    const query = matchMedia(NARROW);
    const change = () => setNarrow(query.matches);
    query.addEventListener('change', change);
    return () => query.removeEventListener('change', change);
  }, []);
  return isNarrow;
}

const label = ({key, seat}: Slot) => (key === 'coordinator' ? 'Coordinator' : `${seat.domain ?? 'Domain'} lead`);
const short = (agent: string) => agent.slice(agent.lastIndexOf('/') + 1);

function Card({slot, token, isLarge, onEnlarge}: {slot: Slot; token: string; isLarge: boolean; onEnlarge: (() => void) | null}) {
  const {seat, isGone, replaced} = slot;
  const why = isGone ? 'It is down or no longer a lead.' : seat.reason;
  return (
    <VStack gap={1} height="100%">
      <HStack gap={2} vAlign="center" wrap="wrap">
        <Heading level={2}>{label(slot)}</Heading>
        <Name>{short(seat.agent)}</Name>
        {onEnlarge && !isLarge && <Button size="sm" variant="ghost" label={`Enlarge ${label(slot)}`} onClick={onEnlarge}>Enlarge</Button>}
      </HStack>
      {replaced && <Text type="supporting">{`Replaced: this was ${short(replaced)}.`}</Text>}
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
  const isNarrow = useNarrow();
  useEffect(() => {
    if (answer) setSlots(before => fill(before, answer.panes));
  }, [answer]);
  const large = largeOf(slots, asked);
  const others = slots.filter(slot => slot !== large);
  return (
    <VStack gap={3}>
      <VStack gap={1}>
        <Heading level={1}>{title}</Heading>
        <Text color="secondary">
          Only herdr panes on the hub’s machine. The size is the pane’s own, set in herdr. No mouse. History is herdr’s recent output, read when
          you ask. The browser keeps some shortcuts, such as Ctrl+W.
        </Text>
      </VStack>
      {answer && !slots.length && <EmptyState headingLevel={2} title="Nobody to show" description="No root coordinator or domain lead is up." />}
      {large && isNarrow && (
        <>
          <HStack gap={2} wrap="wrap">
            {slots.map(slot => (
              <Button key={slot.key} size="sm" variant={slot === large ? 'primary' : 'secondary'} label={label(slot)} onClick={() => setAsked(slot.key)} />
            ))}
          </HStack>
          <div style={{height: '70vh'}}>
            <Card key={large.key} slot={large} token={token} isLarge onEnlarge={null} />
          </div>
        </>
      )}
      {large && !isNarrow && (
        // One grid with a fixed set of children: enlarging moves a card and keeps its socket.
        <div
          style={{
            display: 'grid',
            gap: 16,
            gridTemplateColumns: others.length ? 'minmax(0, 2fr) minmax(0, 1fr)' : 'minmax(0, 1fr)',
            // A seat with no terminal takes its words' height; the terminals share the rest.
            gridTemplateRows: others.map(s => (s.isGone || s.seat.reason ? 'auto' : 'minmax(240px, 1fr)')).join(' ') || '1fr',
            height: `max(calc(100vh - 160px), ${others.length * 256}px)`,
          }}>
          {slots.map(slot => (
            <div key={slot.key} style={slot === large ? {gridColumn: 1, gridRow: '1 / -1', minHeight: 0} : {gridColumn: 2, minHeight: 0}}>
              <Card slot={slot} token={token} isLarge={slot === large} onEnlarge={() => setAsked(slot.key)} />
            </div>
          ))}
        </div>
      )}
    </VStack>
  );
}
