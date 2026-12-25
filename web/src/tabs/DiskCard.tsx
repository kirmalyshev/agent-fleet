// The card of the disk space the fleet cleared (#1715): a compact panel (#1895) of the total,
// the split by repository, kind of data or machine beside a column a day, and four numbers in a
// line, for the period picked (#1995). Only measured sizes are on it (#2102). A row or a day pointed at, focused or tapped shows its details and
// dims the other groups.
import {Card} from '@astryxdesign/core/Card';
import {useMediaQuery} from '@astryxdesign/core/hooks';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {SegmentedControl, SegmentedControlItem} from '@astryxdesign/core/SegmentedControl';
import {Heading, Text} from '@astryxdesign/core/Text';
import {VisuallyHidden} from '@astryxdesign/core/VisuallyHidden';
import {useState, type KeyboardEvent} from 'react';
import {columnsOf, dayName, groupFacts, groupsOf, macCleanups, NOT_RECORDED, periodOf, PERIODS, share, size, SPLITS, type By, type Disk, type Group, type Period, type Told, unrecorded} from '../freed.ts';
import {DISK_PERIOD, load, save} from '../storage.ts';
import {BARE, COLORS, RAIL, Swatch, TipBox, useTip, type Point} from './chart.tsx';

const colorOf = (groups: Group[], i: number) => (groups[i].name === NOT_RECORDED ? 'var(--color-data-neutral)' : COLORS[i]);
const GREEN = 'light-dark(var(--color-data-shamrock-4), var(--color-data-shamrock-3))';
const TEAL = 'light-dark(var(--color-data-teal-5), var(--color-data-teal-3))';

/** One column takes Tab, the arrows go to the others. */
function Days({columns, groups, point, dim}: {columns: ReturnType<typeof columnsOf>; groups: Group[]; point: Point; dim: (g: number) => number}) {
  const [stop, setStop] = useState(columns.length - 1);
  const weekly = !!columns[0]?.weekly;
  const name = (day: string, year = true) => (weekly ? `week of ${dayName(day, year)}` : dayName(day, year));
  const said = (d: (typeof columns)[number]) => (d.bytes ? size(d.bytes) : 'nothing cleared');
  const top = Math.max(1, ...columns.map(d => d.bytes));
  const move = (event: KeyboardEvent<HTMLButtonElement>, from: number) => {
    const to = from + (event.key === 'ArrowRight' ? 1 : event.key === 'ArrowLeft' ? -1 : 0);
    if (to === from || to < 0 || to >= columns.length) return;
    event.preventDefault();
    setStop(to);
    (event.currentTarget.parentElement!.children[to] as HTMLElement).focus();
  };
  return (
    <VStack gap={1}>
      <div role="group" aria-label={`Freed a ${weekly ? 'week' : 'day'}; the largest ${weekly ? 'week' : 'day'} ${size(top)}`} style={{display: 'flex', alignItems: 'stretch', gap: columns.length > 30 ? 1 : 4, height: 116}}>
        {columns.map((d, i) => (
          <button key={d.day} type="button" tabIndex={i === Math.min(stop, columns.length - 1) ? 0 : -1}
            aria-label={`${name(d.day)}: ${said(d)}`} onKeyDown={event => move(event, i)}
            style={{...BARE, flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column', justifyContent: 'flex-end', gap: 2, borderRadius: 4}}
            {...point(`${name(d.day, false)}: ${said(d)}`, [
              ...d.parts.map(p => [p.name, size(p.bytes)] as [string, string]),
              ...(d.bytes ? [['Cleanups', String(d.cleanups)] as [string, string]] : []),
            ])}>
            {/* The first group stands on the baseline. */}
            {d.parts.toReversed().map(p => (
              <span key={p.group} style={{display: 'block', minHeight: 2, height: `${(100 * p.bytes) / top}%`, borderRadius: 3, background: colorOf(groups, p.group), opacity: dim(p.group)}} />
            ))}
          </button>
        ))}
      </div>
      {columns.length > 0 && (
        <HStack hAlign="between">
          <Text type="supporting" color="secondary">{dayName(columns[0].day, false)}</Text>
          {columns.length > 1 && <Text type="supporting" color="secondary">{dayName(columns[columns.length - 1].day, false)}</Text>}
        </HStack>
      )}
    </VStack>
  );
}

export function DiskCard({told}: {told: Told}) {
  const [by, setBy] = useState<By>('repo');
  const [period, setPeriod] = useState<Period>(() => PERIODS.find(p => p.period === load(DISK_PERIOD))?.period ?? 'all');
  const {tip, setTip, point} = useTip();
  const isNarrow = useMediaQuery('(max-width: 640px)');
  // A hub from before does not say what was measured: no card rather than its sums.
  const all: Disk | undefined = told.measured;
  const macs = macCleanups(told, period);
  if (!all || (!all.since && !macCleanups(told, 'all'))) return null;

  // Nothing measured yet: the period and the Macs' line still stand.
  const span = periodOf({...all, since: all.since ?? new Date().toISOString()}, period);
  const {cuts, total} = span;
  const groups = groupsOf(cuts, by);
  const whole = unrecorded(cuts);
  const columns = columnsOf(span, groups, all.by_day);
  const machines = new Set(cuts.map(c => c.host)).size;
  const dim = (group: number) => (tip?.group === undefined || tip.group === group ? 1 : 0.22);
  const about = (i: number) => point(groups[i].name, groupFacts(groups[i], total), i);
  const facts = [
    `${span.cleanups} ${span.cleanups === 1 ? 'cleanup' : 'cleanups'}`,
    `${size(span.per_cleanup)} per cleanup`,
    `${span.days} ${span.days === 1 ? 'day' : 'days'}`,
    `${size(span.per_day)} per day`,
  ].join(' · ');
  const from = all.since?.slice(0, 10);
  const first = told.since?.slice(0, 10);
  const notes = [
    "Counted from the fleet's own log.",
    ...(whole.retired > 0 ? [`${size(whole.retired)} of removed worktrees has no record of kinds and counts as a whole.`] : []),
    ...(whole.swept > 0 ? [`${size(whole.swept)} is from disk sweeps that recorded no repository and no kind of data.`] : []),
  ].join(' ');
  const machinesSaid = `cleared on ${machines === 1 ? '1 machine' : `${machines} machines`}`;
  const sinceSaid = period === 'all' ? `, measured since ${dayName(from ?? '', false)}` : ` in the last ${period} days`;
  return (
    <>
      <Card maxWidth={920} padding={4} style={{background: 'radial-gradient(120% 90% at 0 0, var(--color-background-green), var(--color-background-card) 70%)'}}>
        <VStack gap={2}>
          <HStack gap={3} vAlign="center" hAlign="between" wrap="wrap">
            <Heading level={3}>Disk space cleared</Heading>
            <HStack gap={2} wrap="wrap">
              <SegmentedControl label="Period" value={period} onChange={value => { setPeriod(value as Period); save(DISK_PERIOD, value); setTip(null); }}>
                {PERIODS.map(p => <SegmentedControlItem key={p.period} value={p.period} label={p.label} />)}
              </SegmentedControl>
              <SegmentedControl label="Split by" value={by} onChange={value => { setBy(value as By); setTip(null); }}>
                {SPLITS.map(split => <SegmentedControlItem key={split.by} value={split.by} label={isNarrow ? split.short : split.label} />)}
              </SegmentedControl>
            </HStack>
          </HStack>

          {from && (
            <HStack gap={2} vAlign="end" wrap="wrap">
              <span style={{fontSize: 'var(--font-size-2xl)', fontWeight: 700, lineHeight: 1.2, fontVariantNumeric: 'tabular-nums', backgroundImage: `linear-gradient(90deg, ${GREEN}, ${TEAL})`, backgroundClip: 'text', color: 'transparent'}}>
                {size(total)}
              </span>
              <Text color="secondary">{total ? `${machinesSaid}${sinceSaid}` : `nothing cleared${sinceSaid}`}</Text>
            </HStack>
          )}

          {from && (
            <div style={{display: 'grid', gridTemplateColumns: isNarrow ? 'minmax(0, 1fr)' : 'minmax(0, 1.2fr) minmax(0, 1fr)', gap: isNarrow ? 12 : 24, alignItems: 'end'}}>
              <VStack gap={0}>
                {groups.map((group, i) => (
                  <button key={`${by} ${group.name}`} type="button" {...about(i)}
                    style={{...BARE, display: 'grid', gridTemplateColumns: '10px minmax(0, 1.4fr) minmax(0, 1fr) 72px 34px', gap: 8, alignItems: 'center', textAlign: 'left', padding: '1px 4px', borderRadius: 6, background: tip?.group === i ? RAIL : 'none', opacity: dim(i)}}>
                    <Swatch color={colorOf(groups, i)} />
                    <Text>{group.name}</Text>
                    <span aria-hidden="true" style={{display: 'flex', height: 6, borderRadius: 3, background: RAIL, overflow: 'hidden'}}>
                      <span style={{height: '100%', width: `${Math.max((100 * group.bytes) / total, 0.6)}%`, background: colorOf(groups, i)}} />
                    </span>
                    <span style={{textAlign: 'right'}}><Text type="supporting" color="secondary" hasTabularNumbers>{size(group.bytes)}</Text></span>
                    <span style={{textAlign: 'right'}}><Text type="supporting" color="secondary" hasTabularNumbers>{share(group.bytes, total)}</Text></span>
                  </button>
                ))}
              </VStack>
              <Days columns={columns} groups={groups} point={point} dim={dim} />
            </div>
          )}

          {from && <Text hasTabularNumbers>{facts}</Text>}
          {from && first && first < from && <Text type="supporting" color="secondary">{`${told.cleanups} cleanups since ${dayName(first, false)}. Before ${dayName(from, false)} sizes were not measured exactly and are not counted.`}</Text>}
          {macs > 0 && <Text type="supporting" color="secondary">{`Sizes on a Mac cannot be measured honestly yet and are not counted: ${macs} ${macs === 1 ? 'cleanup' : 'cleanups'}.`}</Text>}
          <Text type="supporting" color="secondary">{notes}</Text>
        </VStack>
        <VisuallyHidden as="div">
          <table>
            <caption>{`Disk space cleared by ${columns[0]?.weekly ? 'week' : 'day'} (UTC)`}</caption>
            <thead>
              <tr>
                <th scope="col">{columns[0]?.weekly ? 'Week of' : 'Day'}</th>
                {groups.map(g => <th key={g.name} scope="col">{g.name}</th>)}
              </tr>
            </thead>
            <tbody>
              {columns.filter(d => d.bytes).map(d => (
                <tr key={d.day}>
                  <th scope="row">{dayName(d.day)}</th>
                  {groups.map((g, i) => <td key={g.name}>{size(d.parts.reduce((n, p) => n + (p.group === i ? p.bytes : 0), 0))}</td>)}
                </tr>
              ))}
            </tbody>
          </table>
        </VisuallyHidden>
      </Card>
      {tip && <TipBox tip={tip} />}
    </>
  );
}
