import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Heading} from '@astryxdesign/core/Text';
import {Tooltip} from '@astryxdesign/core/Tooltip';
import {ago} from '../fleet.ts';
import {Page} from '../Page.tsx';
import {PlainWords} from '../PlainWords.tsx';
import {Repositories} from '../Repositories.tsx';
import {hostRows, hubFacts, type Rest, type Stats} from '../rest.ts';
import {useAsked} from '../useAsked.ts';
import {Facts} from './Facts.tsx';
import {Failures} from './Failures.tsx';
import {Hint} from './marks.tsx';
import type {TabProps} from './tab.ts';
import {Dim, Plain, Sheet, Words, type Column} from './Sheet.tsx';

type Row = ReturnType<typeof hostRows>[number];

/** A value that stands out is an orange Token: the fleet acts on it, not a person. */
const Value = ({children, standsOut}: {children: string; standsOut?: boolean}) =>
  standsOut ? <Hint color="orange" label={children} /> : <Plain>{children}</Plain>;

/** The largest thing on the disk in view, the rest of them in its Tooltip. */
const Largest = ({all}: {all: string}) => (
  <Tooltip content={all}>
    <Dim>{all.split(' · ')[0]}</Dim>
  </Tooltip>
);

const COLUMNS: Column<Row>[] = [
  {key: 'host', header: 'Host', width: 110, phoneWidth: 105, cell: h => (
    <VStack gap={0.5} hAlign="start">
      <Words>{h.key}</Words>
      {h.battery && <Dim>{h.battery}</Dim>}
    </VStack>
  )},
  // Five columns do not fit a phone: what the tab is for stands in one, beside the name.
  {key: 'health', header: 'Load, disk, report', width: 240, isPhoneOnly: true, isFirstOnPhone: true, cell: h => (
    <VStack gap={0.5} hAlign="start">
      {h.load && <Value standsOut={h.isLoaded}>{h.load}</Value>}
      <Value standsOut={h.isFull}>{`${h.disk} free`}</Value>
      {h.largest && <Largest all={h.largest} />}
      <Value standsOut={h.isLate}>{`reported ${ago(h.ts)} ago`}</Value>
    </VStack>
  )},
  {key: 'agents', header: 'Agents', width: 70, phoneWidth: 90, end: true, cell: h => <Plain>{h.agents}</Plain>},
  {key: 'load', header: 'Load 1/5/15', width: 190, end: true, isWideOnly: true, cell: h => <Value standsOut={h.isLoaded}>{h.load}</Value>},
  {key: 'memory', header: 'Memory', width: 110, end: true, cell: h => <Plain>{h.memory}</Plain>},
  {key: 'disk', header: 'Disk free', width: 220, end: true, isWideOnly: true, cell: h => (
    <VStack gap={0.5} hAlign="end">
      <Value standsOut={h.isFull}>{h.disk}</Value>
      {h.largest && <Largest all={h.largest} />}
    </VStack>
  )},
  {key: 'report', header: 'Last report', width: 100, end: true, isWideOnly: true, cell: h => <Value standsOut={h.isLate}>{`${ago(h.ts)} ago`}</Value>},
  {key: 'process', header: 'Up, memory', width: 110, phoneWidth: 140, end: true, cell: h => (
    <VStack gap={0.5} hAlign="end">
      <Plain>{h.up}</Plain>
      <Plain>{h.ownMemory}</Plain>
    </VStack>
  )},
  {key: 'rings', header: 'Rings', width: 90, end: true, cell: h => (
    <HStack gap={1} vAlign="center" hAlign="end" wrap="wrap">
      <Plain>{h.rings}</Plain>
      {!!h.ringFailures && <Failures host={h} of="rings" labels={[{label: `${h.ringFailures} failed`, isWrong: h.isRingWrong}]} />}
    </HStack>
  )},
  {key: 'errors', header: 'Errors', width: 110, end: true, cell: h => {
    const labels = [
      ...(h.herdrErrors ? [{label: `${h.herdrErrors} herdr`, isWrong: h.isHerdrWrong}] : []),
      ...(h.spooled ? [{label: `${h.spooled} spooled`}] : []),
      ...(h.writeFailures ? [{label: `${h.writeFailures} unwritten`, isWrong: h.isWriteWrong}] : []),
    ];
    return (
      <VStack gap={0.5} hAlign="end">
        {labels.length ? <Failures host={h} of="errors" labels={labels} /> : h.herdrErrors === 0 && <Dim>0</Dim>}
      </VStack>
    );
  }},
];

export function HostsTab({title, board, filter, onFilter, token}: TabProps) {
  const fleet = board as Rest;
  const stats = useAsked<Stats>('/stats?since=86400', token, 30_000);
  const rows = hostRows(fleet, stats, filter);
  return (
    <Page title={title} summary="The machines of the fleet: load, memory, disk and when each last reported." filter={filter} onFilter={onFilter}>
      <VStack gap={4}>
        <Facts facts={hubFacts(stats)} />
        {/* A sentence with a command in it: a line of its own, not a narrow column's. */}
        {rows.filter(h => h.cannotStart).map(h => <Dim key={h.key}><PlainWords text={`${h.key}: ${h.cannotStart}`} /></Dim>)}
        <Sheet rows={rows} columns={COLUMNS} filter={filter} empty={['No host has reported', 'Start agent-fleet host on each machine; it reports every minute.']} />
        {!!rows.length && (
          <VStack gap={2} hAlign="start">
            <Heading level={4} accessibilityLevel={2}>Agent programs</Heading>
            <Dim>What the fleet knows how to run on each machine. Whether it is installed there is not shown.</Dim>
            {rows.map(h => (
              <VStack key={h.key} gap={0.5} hAlign="start">
                <Words>{h.key}</Words>
                <Dim>{h.programs || 'sent no list'}</Dim>
              </VStack>
            ))}
          </VStack>
        )}
        <Repositories given={fleet.given} filter={filter} />
      </VStack>
    </Page>
  );
}
