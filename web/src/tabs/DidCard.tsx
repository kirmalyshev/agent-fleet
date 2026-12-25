// The card of what the fleet did (#2008), at the top of the Flow tab: the PRs it finished, a
// column a day by repository, the questions to leads and to you, the work sent back, the time from
// READY to the merge and the time lost waiting. Only what the log records, and from which day.
import {Card} from '@astryxdesign/core/Card';
import {useMediaQuery} from '@astryxdesign/core/hooks';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {SegmentedControl, SegmentedControlItem} from '@astryxdesign/core/SegmentedControl';
import {Heading, Text} from '@astryxdesign/core/Text';
import {VisuallyHidden} from '@astryxdesign/core/VisuallyHidden';
import {useState, type KeyboardEvent, type ReactNode} from 'react';
import {didOf, minutes, OTHERS, type Did} from '../did.ts';
import {dayName, PERIODS, type Period} from '../freed.ts';
import {DID_PERIOD, load, save} from '../storage.ts';
import {BARE, COLORS, RAIL, Swatch, TipBox, useTip, type Point} from './chart.tsx';

type Shown = ReturnType<typeof didOf>;
const colorOf = (name: string, i: number) => (name === OTHERS ? 'var(--color-data-neutral)' : COLORS[i]);
const prs = (n: number) => `${n} ${n === 1 ? 'PR' : 'PRs'}`;

const Big = ({children}: {children: ReactNode}) => (
  <span style={{fontSize: 'var(--font-size-2xl)', fontWeight: 700, lineHeight: 1.2, fontVariantNumeric: 'tabular-nums'}}>{children}</span>
);
const Count = ({n, said}: {n: ReactNode; said: string}) => (
  <HStack gap={1.5} vAlign="end" wrap="wrap">
    <Big>{n}</Big>
    <Text type="supporting" color="secondary">{said}</Text>
  </HStack>
);

/** One column takes Tab, the arrows go to the others. */
function Columns({shown, point}: {shown: Shown; point: Point}) {
  const {columns, repos} = shown;
  const [stop, setStop] = useState(Infinity);
  const weekly = !!columns[0]?.weekly;
  const name = (day: string, year = true) => (weekly ? `week of ${dayName(day, year)}` : dayName(day, year));
  const top = Math.max(1, ...columns.map(c => c.total));
  const move = (event: KeyboardEvent<HTMLButtonElement>, from: number) => {
    const to = from + (event.key === 'ArrowRight' ? 1 : event.key === 'ArrowLeft' ? -1 : 0);
    if (to === from || to < 0 || to >= columns.length) return;
    event.preventDefault();
    setStop(to);
    (event.currentTarget.parentElement!.children[to] as HTMLElement).focus();
  };
  if (!columns.length) return null;
  return (
    <VStack gap={1}>
      <div role="group" aria-label={`PRs finished a ${weekly ? 'week' : 'day'}; the largest ${weekly ? 'week' : 'day'} ${top}`}
        style={{display: 'flex', alignItems: 'stretch', gap: columns.length > 30 ? 1 : 4, height: 96}}>
        {columns.map((c, i) => (
          <button key={c.day} type="button" tabIndex={i === Math.min(stop, columns.length - 1) ? 0 : -1}
            aria-label={`${name(c.day)}: ${prs(c.total)}`} onKeyDown={event => move(event, i)}
            style={{...BARE, flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column-reverse', gap: 2, borderRadius: 'var(--radius-data-key)'}}
            {...point(`${name(c.day, false)}: ${prs(c.total)}`, c.parts.flatMap((n, r) => (n ? [[repos[r].name, String(n)] as [string, string]] : [])))}>
            {c.parts.map((n, r) => n > 0 && (
              <span key={repos[r].name} style={{display: 'block', minHeight: 2, height: `${(100 * n) / top}%`, borderRadius: 'var(--radius-data-key)', background: colorOf(repos[r].name, r)}} />
            ))}
          </button>
        ))}
      </div>
      <HStack hAlign="between">
        <Text type="supporting" color="secondary">{dayName(columns[0].day, false)}</Text>
        {columns.length > 1 && <Text type="supporting" color="secondary">{dayName(columns[columns.length - 1].day, false)}</Text>}
      </HStack>
    </VStack>
  );
}

function Asked({name, n, top, color}: {name: string; n: number; top: number; color: string}) {
  return (
    <div style={{display: 'grid', gridTemplateColumns: 'minmax(0, 1fr) minmax(0, 1.4fr) 44px', gap: 8, alignItems: 'center'}}>
      <Text wordBreak="break-word">{name}</Text>
      <span aria-hidden="true" style={{display: 'block', height: 6, borderRadius: 'var(--radius-data-key)', background: RAIL, overflow: 'hidden'}}>
        <span style={{display: 'block', height: '100%', borderRadius: 'var(--radius-data-key)', width: `${(100 * n) / top}%`, background: color}} />
      </span>
      <span style={{textAlign: 'right'}}><Text type="supporting" color="secondary" hasTabularNumbers>{n}</Text></span>
    </div>
  );
}

export function DidCard({did}: {did: Did}) {
  const [period, setPeriod] = useState<Period>(() => PERIODS.find(p => p.period === load(DID_PERIOD))?.period ?? 'all');
  const {tip, setTip, point} = useTip();
  const isNarrow = useMediaQuery('(max-width: 640px)');
  const shown = didOf(did, period);
  const top = Math.max(1, ...shown.leads.map(l => l.n));
  const said = period === 'all' ? 'in all the log' : `in the last ${period} days`;
  const since = ([['merges', did.since.merges], ['reviews', did.since.reviews], ['questions to you', did.since.asked_operator],
    ['questions to leads', did.since.asked_leads], ['waiting', did.since.waiting]] as const)
    .flatMap(([label, day]) => (day ? [`${label} ${dayName(day, false)}`] : []));
  const grid = (columns: string) => ({display: 'grid', gridTemplateColumns: isNarrow ? 'minmax(0, 1fr)' : columns, gap: isNarrow ? 14 : 24});
  const {waiting} = shown;

  return (
    <>
      <Card maxWidth={920} padding={4}>
        <VStack gap={3}>
          <HStack gap={3} vAlign="center" hAlign="between" wrap="wrap">
            <Heading level={3}>What the fleet did</Heading>
            <SegmentedControl label="Period" value={period} onChange={value => { setPeriod(value as Period); save(DID_PERIOD, value); setTip(null); }}>
              {PERIODS.map(p => <SegmentedControlItem key={p.period} value={p.period} label={p.label} />)}
            </SegmentedControl>
          </HStack>

          <div style={grid('minmax(0, 1.2fr) minmax(0, 1fr)')}>
            <VStack gap={1.5}>
              <Heading level={4}>PRs the fleet finished</Heading>
              <Count n={shown.merged} said={`merged ${said}`} />
              <Columns shown={shown} point={point} />
              <HStack gap={3} wrap="wrap">
                {shown.repos.map((r, i) => (
                  <HStack key={r.name} gap={1.5} vAlign="center">
                    <Swatch color={colorOf(r.name, i)} />
                    <Text type="supporting">{`${r.name} ${r.n}`}</Text>
                  </HStack>
                ))}
              </HStack>
            </VStack>
            <VStack gap={1.5}>
              <Heading level={4}>Questions</Heading>
              <HStack gap={3} wrap="wrap">
                <Count n={shown.toLeads} said="from implementers to a lead" />
                <Count n={shown.toYou} said="reached you, from leads and agents" />
              </HStack>
              {shown.leads.map(l => <Asked key={l.name} name={l.name} n={l.n} top={top} color={l.name === OTHERS ? 'var(--color-data-neutral)' : COLORS[0]} />)}
            </VStack>
          </div>

          <div style={{...grid('minmax(0, 1fr) minmax(0, 1fr) minmax(0, 2fr)'), borderTop: '1px solid var(--color-border)', paddingTop: 12}}>
            <VStack gap={1}>
              <Heading level={4}>Sent back before merge</Heading>
              <Big>{shown.reviewed ? `${Math.round((100 * shown.sentBack) / shown.reviewed)}%` : '—'}</Big>
              <Text type="supporting" color="secondary">{`${shown.sentBack} of ${shown.reviewed} reviewed ${shown.reviewed === 1 ? 'PR' : 'PRs'} got changes asked`}</Text>
            </VStack>
            <VStack gap={1}>
              <Heading level={4}>READY to merge</Heading>
              <Big>{shown.p50 === null ? '—' : minutes(shown.p50)}</Big>
              <Text type="supporting" color="secondary">{shown.p90 === null ? 'no merge after a READY' : `median · 9 in 10 within ${minutes(shown.p90)}`}</Text>
            </VStack>
            {waiting && (
              <VStack gap={1}>
                <Heading level={4}>Time lost waiting</Heading>
                <Text type="supporting" color="secondary">An agent with a task stood still, waiting for</Text>
                <HStack gap={4} wrap="wrap">
                  <Count n={`${waiting.you} h`} said="you" />
                  <Count n={`${waiting.lead} h`} said="its lead or a reviewer" />
                  <Count n={`${waiting.ci} h`} said="CI" />
                </HStack>
                <Text type="supporting" color="secondary">{`For ${waiting.unknown} hours more the log does not say why.`}</Text>
              </VStack>
            )}
          </div>

          <Text type="supporting" color="secondary">{`From the fleet's own log.${since.length ? ` Counted from: ${since.join(' · ')}.` : ''}${waiting ? ' Waiting for CI is counted only where the log names it.' : ''}`}</Text>
        </VStack>
        <VisuallyHidden as="div">
          <table>
            <caption>{`PRs finished by ${shown.columns[0]?.weekly ? 'week' : 'day'} (UTC)`}</caption>
            <thead><tr><th scope="col">{shown.columns[0]?.weekly ? 'Week of' : 'Day'}</th>{shown.repos.map(r => <th key={r.name} scope="col">{r.name}</th>)}</tr></thead>
            <tbody>
              {shown.columns.filter(c => c.total).map(c => (
                <tr key={c.day}><th scope="row">{dayName(c.day)}</th>{c.parts.map((n, r) => <td key={shown.repos[r].name}>{n}</td>)}</tr>
              ))}
            </tbody>
          </table>
        </VisuallyHidden>
      </Card>
      {tip && <TipBox tip={tip} />}
    </>
  );
}
