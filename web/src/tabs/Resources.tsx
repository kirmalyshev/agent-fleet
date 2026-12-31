import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Heading, Text} from '@astryxdesign/core/Text';
import {AgentLink} from '../agentLink.tsx';
import {ago, indexes, type HeavyQueue} from '../fleet.ts';
import {matches, shortId} from '../findings.ts';
import {Page} from '../Page.tsx';
import {resourceRows, type Holder, type Rest} from '../rest.ts';
import {named, seatOf} from '../team.ts';
import {Flags, Gone, Hint, Marked, Members} from './marks.tsx';
import type {TabProps} from './tab.ts';
import {Dim, Plain, Sheet, Words, type Column} from './Sheet.tsx';

const clock = (ts?: string | null) => (ts ? new Date(ts).toLocaleTimeString([], {hour: '2-digit', minute: '2-digit'}) : '');

/** How many waiting jobs a machine's list shows; an agent's own place also stands on Agents. */
const SHOWN = 5;

export function ResourcesTab({title, board, filter, onFilter, card}: TabProps) {
  const fleet = board as Rest;
  const {resources, limits, quotas} = resourceRows(fleet, filter, card);
  const ix = indexes(fleet);
  // A team's agent is named by its lead, and is in the row's details (#1718).
  const member = (h?: Holder | null) => (h?.scope && fleet.under?.[h.scope] ? named(fleet, h.scope) : null);
  const who = (h: Holder) => (
    <>
      {h.scope ? <AgentLink agent={seatOf(fleet, h.scope)} name={member(h)?.head ?? h.scope} /> : `pid ${h.pid}`}
      {h.cwd && ` · ${shortId(h.cwd)}`}
    </>
  );
  const flags = (key: string) => <HStack gap={1} wrap="wrap"><Flags flags={ix.flags(key)} /></HStack>;

  const held: Column<(typeof resources)[number]>[] = [
    {key: 'resource', header: 'Resource', width: 180, phoneWidth: 115, cell: r => <Marked isMarked={r.key === card}><Words>{r.key}</Words></Marked>},
    {key: 'holder', header: 'Holder', width: 180, phoneWidth: 125, isFirstOnPhone: true, cell: r => (r.holder ? (
      <VStack gap={0.5}>
        <Text type="code" wordBreak="break-word">{who(r.holder)}</Text>
        <Members id={`holds ${r.key}`} agents={member(r.holder) ? [r.holder.scope!] : []} />
      </VStack>
    ) : <Hint color="green" label="free" />)},
    {key: 'for', header: 'For', width: 80, end: true, cell: r => <Plain>{ago(r.holder?.since)}</Plain>},
    {key: 'queue', header: 'Queue', width: 220, phoneWidth: 100, isFirstOnPhone: true, cell: r => (r.waiting.length
      ? (
        <VStack gap={0.5}>
          {r.waiting.map((w, i) => <Dim key={i}>{`${i + 1}. `}{who(w)}{` · ${ago(w.since)}`}</Dim>)}
          <Members id={`waits ${r.key}`} agents={r.waiting.flatMap(w => (member(w) ? [w.scope!] : []))} />
        </VStack>
      )
      : <Dim>–</Dim>)},
    {key: 'findings', header: 'Findings', width: 120, cell: r => flags(r.key)},
  ];
  // A filter looks through every waiter; a machine's own name keeps its whole queue. A place is
  // the job's place in the queue, whatever the filter leaves out.
  const jobsOf = (q: HeavyQueue) => [
    ...q.running.map(j => ({...j, key: `${q.host} ${j.pid}`, what: q.oldest_only ? 'runs (oldest)' : 'runs'})),
    ...q.waiting.map((j, i) => ({...j, key: `${q.host} ${j.pid}`, what: `waits, place ${i + 1} of ${q.waiting.length}`})).slice(0, filter ? undefined : SHOWN),
  ].filter(j => matches(filter, q.host) || matches(filter, j.agent ?? '', j.scope ?? ''));
  const moreOf = (q: HeavyQueue) => (filter ? 0 : q.waiting.length - SHOWN);
  const jobs: Column<ReturnType<typeof jobsOf>[number]>[] = [
    {key: 'who', header: 'Agent', width: 180, phoneWidth: 125, isFirstOnPhone: true, cell: j => (j.agent ? <AgentLink agent={j.agent} /> : <Words>{`no agent (process ${j.pid})`}</Words>)},
    {key: 'what', header: 'Job', width: 160, phoneWidth: 130, isFirstOnPhone: true, cell: j => <Words>{j.what}</Words>},
    {key: 'for', header: 'For', width: 80, end: true, cell: j => <Plain>{ago(j.since)}</Plain>},
    {key: 'scope', header: 'Command', width: 420, cell: j => <Dim>{j.scope ?? '?'}</Dim>},
  ];
  const queues = (fleet.heavy ?? []).filter(q => matches(filter, q.host, ...[...q.running, ...q.waiting].flatMap(j => [j.agent ?? '', j.scope ?? ''])));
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
        {queues.length > 0 && (
          <VStack gap={2}>
            <Heading level={2}>Big jobs</Heading>
            {queues.map(q => (
              <VStack key={q.host} gap={1}>
                <Words>{`${q.host}: ${q.count} run, ${q.waiting.length} wait for the machine`}</Words>
                <Sheet rows={jobsOf(q)} columns={jobs} filter={filter} />
                {moreOf(q) > 0 && <Dim>{`and ${moreOf(q)} more wait`}</Dim>}
                {q.count > q.running.length && <Dim>{q.oldest_only ? 'This host names only the oldest running job.' : `and ${q.count - q.running.length} more run`}</Dim>}
                {q.next && <Dim>{q.next}</Dim>}
              </VStack>
            ))}
          </VStack>
        )}
        {card && !resources.some(r => r.key === card) && <Gone says="That resource is not held any more." />}
        <Sheet rows={resources} columns={held} filter={filter} isWhole={!!card} empty={['No resource is held', 'Hosts started with --lock report who holds each lock and who waits for it.']} />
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
