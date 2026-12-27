// The Doorbells tab's section of messages to and from another fleet (#2570). The words of the
// other fleet are a stranger's: drawn as plain text, no link made of them.
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Heading, Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import {acrossLine, acrossRows, isQuestion, linkLine, person, refLink, type AcrossRow} from '../across.ts';
import {ExtLink} from '../ExtLink.tsx';
import {matches} from '../findings.ts';
import {ago} from '../fleet.ts';
import type {Rest} from '../rest.ts';
import {Fold} from './marks.tsx';
import {Dim, Plain, Sheet, Words, type Column} from './Sheet.tsx';

const Name = ({address}: {address: string}) => (
  <span title={address}>
    <Words>{person(address)}</Words>
  </span>
);

function Ref({value}: {value: string}) {
  const href = refLink(value);
  return href ? <ExtLink href={href} hasUnderline>{value}</ExtLink> : <Words>{value}</Words>;
}

/** A question says whether it was answered; another message how far it got. */
function Reached({t}: {t: AcrossRow}) {
  const {state, at} = t.phase;
  if (state === 'failed') {
    return (
      <VStack gap={0.5} hAlign="start">
        <Token size="sm" color="red" label="failed" />
        <Dim>{t.from.startsWith('peer:') ? 'It never reached the agent here.' : 'It did not arrive. Send it again if it still matters.'}</Dim>
      </VStack>
    );
  }
  if (!isQuestion(t) || state === 'answered') return <Plain>{state}</Plain>;
  return (
    <VStack gap={0.5}>
      <Text>no answer yet</Text>
      <Dim>{state === 'read' ? `read ${ago(at)} ago` : state}</Dim>
    </VStack>
  );
}

const COLUMNS: Column<AcrossRow>[] = [
  {key: 'message', header: 'Message', width: 200, isPhoneOnly: true, cell: t => (
    <VStack gap={0.5}>
      <Fold>{t.text}</Fold>
      <HStack gap={1} wrap="wrap" vAlign="center">
        <Name address={t.from} />
        <Dim>→</Dim>
        <Name address={t.to} />
      </HStack>
      <Dim>{`${t.kind} · ${ago(t.since)} ago`}</Dim>
      <Ref value={t.ref} />
    </VStack>
  )},
  {key: 'text', header: 'Message', width: 260, isWideOnly: true, cell: t => <Fold>{t.text}</Fold>},
  {key: 'sent', header: 'Sent', width: 80, end: true, isWideOnly: true, cell: t => <Plain>{ago(t.since)}</Plain>},
  {key: 'from', header: 'From', width: 140, isWideOnly: true, cell: t => <Name address={t.from} />},
  {key: 'to', header: 'To', width: 140, isWideOnly: true, cell: t => <Name address={t.to} />},
  {key: 'kind', header: 'Kind', width: 90, isWideOnly: true, cell: t => <Plain>{t.kind}</Plain>},
  {key: 'ref', header: 'Ref', width: 150, isWideOnly: true, cell: t => <Ref value={t.ref} />},
  {key: 'state', header: 'State', width: 170, phoneWidth: 120, isFirstOnPhone: true, cell: t => <Reached t={t} />},
];

/** Nothing at all while there is no linked fleet and no such message. */
export function Across({board, filter}: {board: Rest; filter: string}) {
  const tells = board.state.peer_tells ?? {};
  const any = Object.keys(tells).length > 0;
  if (!any && !board.peers?.length) return null;
  const {rows, isCut, waiting, failed} = acrossRows(tells, t => matches(filter, t.from, t.to, person(t.from), person(t.to), t.kind, t.ref, t.text), Date.now());
  return (
    <VStack gap={2}>
      <VStack gap={0.5}>
        <Heading level={2}>Other fleets</Heading>
        <Text type="supporting" color="secondary">{acrossLine(waiting, failed, any)}</Text>
        {(board.peers ?? []).map(link => (
          <Text key={link.name} type="supporting" color="secondary">
            {/* While it is down nothing goes out. */}
            <span style={link.connected ? undefined : {color: 'var(--color-text-orange)'}}>{linkLine(link)}</span>
          </Text>
        ))}
      </VStack>
      {any && <Sheet rows={rows} columns={COLUMNS} filter={filter} empty={['Nothing new', 'Older messages are in agent-fleet sent --across.']} foot={isCut ? <Dim>more in agent-fleet sent --across</Dim> : undefined} />}
    </VStack>
  );
}
