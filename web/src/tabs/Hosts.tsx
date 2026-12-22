import {HStack, VStack} from '@astryxdesign/core/Layout';
import {ago} from '../fleet.ts';
import {Page} from '../Page.tsx';
import {hostRows, hubFacts, type Rest, type Stats} from '../rest.ts';
import {useAsked} from '../useAsked.ts';
import {Facts} from './Facts.tsx';
import {Hint} from './marks.tsx';
import type {TabProps} from './tab.ts';
import {Dim, Plain, Sheet, Words, type Column} from './Sheet.tsx';

type Row = ReturnType<typeof hostRows>[number];

/** A value that stands out is an orange Token: the fleet acts on it, not a person. */
const Value = ({children, standsOut}: {children: string; standsOut?: boolean}) =>
  standsOut ? <Hint color="orange" label={children} /> : <Plain>{children}</Plain>;
const Count = ({value}: {value?: number}) => (value ? <Hint color="orange" label={`${value}`} /> : <Dim>{value ?? ''}</Dim>);

const COLUMNS: Column<Row>[] = [
  {key: 'host', header: 'Host', width: 100, cell: h => <Words>{h.key}</Words>},
  {key: 'agents', header: 'Agents', width: 70, end: true, cell: h => <Plain>{h.agents}</Plain>},
  {key: 'load', header: 'Load 1/5/15', width: 150, end: true, cell: h => <Value standsOut={h.isLoaded}>{h.load}</Value>},
  {key: 'memory', header: 'Memory', width: 110, end: true, cell: h => <Plain>{h.memory}</Plain>},
  {key: 'disk', header: 'Disk free', width: 150, end: true, cell: h => (
    <VStack gap={0.5} hAlign="end">
      <Value standsOut={h.isFull}>{h.disk}</Value>
      {h.largest && <Dim>{h.largest}</Dim>}
    </VStack>
  )},
  {key: 'report', header: 'Last report', width: 100, end: true, cell: h => <Value standsOut={h.isLate}>{`${ago(h.ts)} ago`}</Value>},
  {key: 'up', header: 'Up', width: 70, end: true, cell: h => <Plain>{h.up}</Plain>},
  {key: 'own', header: 'Host memory', width: 120, end: true, cell: h => <Plain>{h.ownMemory}</Plain>},
  {key: 'rings', header: 'Rings', width: 90, end: true, cell: h => (
    <HStack gap={1} vAlign="center" hAlign="end" wrap="wrap">
      <Plain>{h.rings}</Plain>
      {!!h.ringFailures && <Hint color="orange" label={`${h.ringFailures} failed`} />}
    </HStack>
  )},
  {key: 'errors', header: 'herdr errors', width: 120, end: true, cell: h => <Count value={h.herdrErrors} />},
  {key: 'spooled', header: 'Spooled', width: 70, end: true, cell: h => <Count value={h.spooled} />},
];

export function HostsTab({title, board, filter, onFilter, token}: TabProps) {
  const fleet = board as Rest;
  const stats = useAsked<Stats>('/stats?since=86400', token, 30_000);
  return (
    <Page title={title} summary="The machines of the fleet: load, memory, disk and when each last reported." filter={filter} onFilter={onFilter}>
      <VStack gap={4}>
        <Facts facts={hubFacts(stats)} />
        <Sheet rows={hostRows(fleet, stats, filter)} columns={COLUMNS} filter={filter} empty={['No host has reported', 'Start agent-fleet host on each machine; it reports every minute.']} />
      </VStack>
    </Page>
  );
}
