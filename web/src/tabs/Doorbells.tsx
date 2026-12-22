import {shortId} from '../findings.ts';
import {VStack} from '@astryxdesign/core/Layout';
import {Heading, Text} from '@astryxdesign/core/Text';
import {ago} from '../fleet.ts';
import {Page} from '../Page.tsx';
import {doorbellFacts, doorbellRows, type Rest, type Stats} from '../rest.ts';
import {useAsked} from '../useAsked.ts';
import {Facts} from './Facts.tsx';
import type {TabProps} from './tab.ts';
import {Dim, Plain, Sheet, Words, type Column} from './Sheet.tsx';

type Row = ReturnType<typeof doorbellRows>['unread'][number];

const SHARED: Column<Row>[] = [
  {key: 'from', header: 'From', width: 140, cell: m => <Words>{shortId(m.from)}</Words>},
  {key: 'to', header: 'To', width: 140, cell: m => <Words>{shortId(m.to)}</Words>},
  {key: 'kind', header: 'Kind', width: 90, cell: m => <Plain>{m.kind}</Plain>},
];
const TEXT: Column<Row> = {key: 'text', header: 'Text', width: 280, cell: m => <Dim>{m.text}</Dim>};
const UNDELIVERED: Column<Row>[] = [
  {key: 'waiting', header: 'Waiting', width: 90, end: true, cell: m => <Plain>{ago(m.since)}</Plain>},
  ...SHARED,
  {key: 'ref', header: 'Ref', width: 120, isWideOnly: true, cell: m => <Words>{m.ref ?? ''}</Words>},
  TEXT,
];
const UNREAD: Column<Row>[] = [
  {key: 'unread', header: 'Unread', width: 100, end: true, cell: m => <Plain>{ago(m.mail.at)}</Plain>},
  ...SHARED,
  {key: 'rings', header: 'Rings', width: 70, end: true, isWideOnly: true, cell: m => <Plain>{m.mail.rings}</Plain>},
  TEXT,
];

function Section({title, note, children}: {title: string; note: string; children: React.ReactNode}) {
  return (
    <VStack gap={2}>
      <VStack gap={0.5}>
        <Heading level={2}>{title}</Heading>
        <Text type="supporting" color="secondary">{note}</Text>
      </VStack>
      {children}
    </VStack>
  );
}

export function DoorbellsTab({title, board, filter, onFilter, token}: TabProps) {
  const fleet = board as Rest;
  const stats = useAsked<Stats>('/stats?since=86400', token, 30_000);
  const {undelivered, unread} = doorbellRows(fleet, filter);
  return (
    <Page title={title} summary="Messages between agents that have not arrived or have not been read." filter={filter} onFilter={onFilter}>
      <VStack gap={6}>
        <Facts facts={doorbellFacts(stats)} />
        <Section title="Undelivered" note="Waiting for the recipient to be free.">
          <Sheet rows={undelivered} columns={UNDELIVERED} filter={filter} empty={['Every doorbell is delivered', 'A message waits here only while its recipient is busy or its host is out of reach.']} />
        </Section>
        <Section title="Unread" note="Delivered, not read with agent-fleet read; rung again with backoff.">
          <Sheet rows={unread} columns={UNREAD} filter={filter} empty={['Every delivered doorbell is read', 'A message waits here from its delivery until its recipient runs agent-fleet read.']} />
        </Section>
      </VStack>
    </Page>
  );
}
