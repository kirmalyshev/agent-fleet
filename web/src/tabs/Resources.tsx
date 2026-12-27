import {shortId} from '../findings.ts';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Heading} from '@astryxdesign/core/Text';
import {ago, indexes} from '../fleet.ts';
import {Page} from '../Page.tsx';
import {resourceRows, type Holder, type Rest} from '../rest.ts';
import {named} from '../team.ts';
import {Flags, Hint, Members} from './marks.tsx';
import type {TabProps} from './tab.ts';
import {Dim, DimWords, Plain, Sheet, Words, type Column} from './Sheet.tsx';

const clock = (ts?: string | null) => (ts ? new Date(ts).toLocaleTimeString([], {hour: '2-digit', minute: '2-digit'}) : '');

export function ResourcesTab({title, board, filter, onFilter}: TabProps) {
  const fleet = board as Rest;
  const {resources, limits, quotas} = resourceRows(fleet, filter);
  const ix = indexes(fleet);
  // A team's agent is named by its lead, and is in the row's details (#1718).
  const member = (h?: Holder | null) => (h?.scope && fleet.under?.[h.scope] ? named(fleet, h.scope) : null);
  const who = (h: Holder) => [member(h)?.head ?? (h.scope || `pid ${h.pid}`), h.cwd ? shortId(h.cwd) : ''].filter(Boolean).join(' · ');
  const flags = (key: string) => <HStack gap={1} wrap="wrap"><Flags flags={ix.flags(key)} /></HStack>;

  const held: Column<(typeof resources)[number]>[] = [
    {key: 'resource', header: 'Resource', width: 180, phoneWidth: 115, cell: r => <Words>{r.key}</Words>},
    {key: 'holder', header: 'Holder', width: 180, phoneWidth: 125, isFirstOnPhone: true, cell: r => (r.holder ? (
      <VStack gap={0.5}>
        <Words>{who(r.holder)}</Words>
        <Members id={`holds ${r.key}`} names={[member(r.holder)?.member ?? []].flat()} />
      </VStack>
    ) : <Hint color="green" label="free" />)},
    {key: 'for', header: 'For', width: 80, end: true, cell: r => <Plain>{ago(r.holder?.since)}</Plain>},
    {key: 'queue', header: 'Queue', width: 220, phoneWidth: 100, isFirstOnPhone: true, cell: r => (r.waiting.length
      ? (
        <VStack gap={0.5}>
          {r.waiting.map((w, i) => <DimWords key={i}>{`${i + 1}. ${who(w)} · ${ago(w.since)}`}</DimWords>)}
          <Members id={`waits ${r.key}`} names={r.waiting.flatMap(w => member(w)?.member ?? [])} />
        </VStack>
      )
      : <Dim>–</Dim>)},
    {key: 'findings', header: 'Findings', width: 120, cell: r => flags(r.key)},
  ];
  const rules: Column<(typeof limits)[number]>[] = [
    {key: 'rule', header: 'Rule', width: 160, cell: l => <Words>{l.key}</Words>},
    {key: 'max', header: 'At most', width: 80, phoneWidth: 90, end: true, cell: l => <Plain>{l.max}</Plain>},
    {key: 'of', header: 'Of', width: 200, cell: l => <Words>{l.resources.join(' / ')}</Words>},
    {key: 'until', header: 'Until', width: 90, end: true, cell: l => (l.until && Date.parse(l.until) < Date.now() ? <Dim>expired</Dim> : <Plain>{clock(l.until)}</Plain>)},
    {key: 'findings', header: 'Findings', width: 120, cell: l => flags(l.key)},
  ];
  const plans: Column<(typeof quotas)[number]>[] = [
    {key: 'quota', header: 'Quota', width: 180, phoneWidth: 130, cell: q => (
      <HStack gap={1} vAlign="center" wrap="wrap">
        {q.exhausted && <Hint color="orange" label="exhausted" />}
        <Words>{q.key}</Words>
      </HStack>
    )},
    {key: 'plan', header: 'Plan', width: 100, cell: q => <Words>{q.plan ?? ''}</Words>},
    {key: 'windows', header: 'Windows', width: 260, phoneWidth: 200, isFirstOnPhone: true, cell: q => (
      <Dim>{q.windows.map(w => `${w.name} ${Math.round(w.used_pct)}%${w.resets_at ? ` (resets ${clock(w.resets_at)})` : ''}`).join(' · ')}</Dim>
    )},
    {key: 'read', header: 'Read', width: 90, end: true, cell: q => <Plain>{`${ago(q.read_at)} ago`}</Plain>},
    {key: 'findings', header: 'Findings', width: 120, cell: q => flags(q.key)},
  ];

  return (
    <Page title={title} summary="Who holds each lock, who waits for it, and what is left of each quota." filter={filter} onFilter={onFilter}>
      <VStack gap={4}>
        <Sheet rows={resources} columns={held} filter={filter} empty={['No resource is held', 'Hosts started with --lock report who holds each lock and who waits for it.']} />
        {limits.length > 0 && (
          <VStack gap={2}>
            <Heading level={2}>Capacity rules</Heading>
            <Sheet rows={limits} columns={rules} filter={filter} />
          </VStack>
        )}
        {quotas.length > 0 && (
          <VStack gap={2}>
            <Heading level={2}>Quotas</Heading>
            <Sheet rows={quotas} columns={plans} filter={filter} />
          </VStack>
        )}
      </VStack>
    </Page>
  );
}
