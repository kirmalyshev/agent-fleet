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

// A phone leads with the message, who sent it to whom under it: that is what the tab is for.
const MESSAGE: Column<Row> = {key: 'message', header: 'Message', width: 220, isPhoneOnly: true, cell: m => (
  <VStack gap={0.5}>
    <Text wordBreak="break-word">{m.text}</Text>
    <Dim>{`${shortId(m.from)} → ${shortId(m.to)}`}</Dim>
  </VStack>
)};
const NAMES: Column<Row>[] = [
  {key: 'from', header: 'From', width: 150, isWideOnly: true, cell: m => <Words>{shortId(m.from)}</Words>},
  {key: 'to', header: 'To', width: 150, isWideOnly: true, cell: m => <Words>{shortId(m.to)}</Words>},
];
const KIND: Column<Row> = {key: 'kind', header: 'Kind', width: 100, cell: m => <Plain>{m.kind}</Plain>};
const TEXT: Column<Row> = {key: 'text', header: 'Text', width: 420, isWideOnly: true, cell: m => <Dim>{m.text}</Dim>};
const UNDELIVERED: Column<Row>[] = [
  MESSAGE,
  {key: 'waiting', header: 'Waiting', width: 80, end: true, cell: m => <Plain>{ago(m.since)}</Plain>},
  ...NAMES,
  KIND,
  {key: 'ref', header: 'Ref', width: 170, cell: m => <Words whole={18}>{m.ref ?? ''}</Words>},
  TEXT,
];
const UNREAD: Column<Row>[] = [
  MESSAGE,
  {key: 'unread', header: 'Unread', width: 80, end: true, cell: m => <Plain>{ago(m.mail.at)}</Plain>},
  ...NAMES,
  KIND,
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
