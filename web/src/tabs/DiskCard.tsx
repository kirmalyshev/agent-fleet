// The card of the disk space the fleet cleared (#1715): a compact panel (#1895) of the total,
// the split by repository, kind of data or machine beside a column a day, and four numbers in a
// line. Only what was measured exactly is counted. A row or a day pointed at, focused or tapped
// shows its details and dims the other groups.
import {Card} from '@astryxdesign/core/Card';
import {useMediaQuery} from '@astryxdesign/core/hooks';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {SegmentedControl, SegmentedControlItem} from '@astryxdesign/core/SegmentedControl';
import {Heading, Text} from '@astryxdesign/core/Text';
import {VisuallyHidden} from '@astryxdesign/core/VisuallyHidden';
import {useEffect, useLayoutEffect, useRef, useState, type CSSProperties, type KeyboardEvent, type PointerEvent, type FocusEvent} from 'react';
import {dayColumns, dayName, exactOf, groupFacts, groupsOf, NOT_RECORDED, share, size, SPLITS, type By, type Disk, type Group, unrecorded} from '../freed.ts';

const COLORS = ['indigo', 'cyan', 'orange', 'teal', 'pink', 'green', 'brown'].map(name => `var(--color-data-categorical-${name})`);
const colorOf = (groups: Group[], i: number) => (groups[i].name === NOT_RECORDED ? 'var(--color-data-neutral)' : COLORS[i]);
const RAIL = 'var(--color-background-muted)';
const GREEN = 'light-dark(var(--color-data-shamrock-4), var(--color-data-shamrock-3))';
const TEAL = 'light-dark(var(--color-data-teal-5), var(--color-data-teal-3))';

/** A button that looks like what is in it. */
const BARE: CSSProperties = {font: 'inherit', color: 'inherit', border: 0, background: 'none', padding: 0, cursor: 'default', minWidth: 0};

type Tip = {title: string; facts: [string, string][]; group?: number; x: number; y: number};
type Point = (title: string, facts: [string, string][], group?: number) => Record<string, unknown>;

/** Beside the point, and inside the window. */
function TipBox({tip}: {tip: Tip}) {
  const box = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const node = box.current!;
    const {width, height} = node.getBoundingClientRect();
    node.style.left = `${Math.max(8, Math.min(tip.x + 14, innerWidth - width - 8))}px`;
    node.style.top = `${tip.y + 18 + height > innerHeight ? Math.max(8, tip.y - height - 12) : tip.y + 18}px`;
  }, [tip]);
  return (
    <div ref={box} role="status" style={{position: 'fixed', zIndex: 10, pointerEvents: 'none', maxWidth: 290, padding: '12px 14px', borderRadius: 12, background: 'var(--color-background-popover)', border: '1px solid var(--color-border-emphasized)', boxShadow: '0 6px 24px #0004'}}>
      <VStack gap={0.5}>
        <Text weight="bold">{tip.title}</Text>
        {tip.facts.map(([label, value]) => (
          <HStack key={label} gap={4} hAlign="between">
            <Text type="supporting" color="secondary">{label}</Text>
            <Text type="supporting" hasTabularNumbers>{value}</Text>
          </HStack>
        ))}
      </VStack>
    </div>
  );
}

const Swatch = ({color}: {color: string}) => (
  <span aria-hidden="true" style={{display: 'block', width: 10, height: 10, borderRadius: 3, background: color, flexShrink: 0}} />
);

/** One column takes Tab, the arrows go to the others. */
function Days({columns, groups, point, dim}: {columns: ReturnType<typeof dayColumns>; groups: Group[]; point: Point; dim: (g: number) => number}) {
  const [stop, setStop] = useState(columns.length - 1);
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
      <div role="group" aria-label={`Freed a day; the largest day ${size(top)}`} style={{display: 'flex', alignItems: 'stretch', gap: columns.length > 30 ? 1 : 4, height: 116}}>
        {columns.map((d, i) => (
          <button key={d.day} type="button" tabIndex={i === Math.min(stop, columns.length - 1) ? 0 : -1}
            aria-label={`${dayName(d.day)}: ${d.bytes ? size(d.bytes) : 'nothing cleared'}`} onKeyDown={event => move(event, i)}
            style={{...BARE, flex: 1, display: 'flex', flexDirection: 'column', justifyContent: 'flex-end', gap: 2, borderRadius: 4}}
            {...point(`${dayName(d.day, false)}: ${d.bytes ? size(d.bytes) : 'nothing cleared'}`,
              [...d.parts.map(p => [p.name, size(p.bytes)] as [string, string]), ...(d.bytes ? [['Cleanups', String(d.cleanups)] as [string, string]] : [])])}>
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

export function DiskCard({disk: all}: {disk: Disk}) {
  const [by, setBy] = useState<By>('repo');
  const [tip, setTip] = useState<Tip | null>(null);
  const isNarrow = useMediaQuery('(max-width: 640px)');
  useEffect(() => {
    const hide = (event: globalThis.KeyboardEvent) => { if (event.key === 'Escape') setTip(null); };
    addEventListener('keydown', hide);
    return () => removeEventListener('keydown', hide);
  }, []);
  if (!all.since || !all.cuts?.length) return null;

  const disk = exactOf(all);
  const cuts = disk.cuts!;
  const groups = groupsOf(cuts, by);
  const whole = unrecorded(cuts);
  const columns = dayColumns(disk, groups);
  const machines = new Set(cuts.map(c => c.host)).size;
  const dim = (group: number) => (tip?.group === undefined || tip.group === group ? 1 : 0.22);
  const point: Point = (title, facts, group) => {
    const at = (x: number, y: number) => setTip({title, facts, group, x, y});
    const under = (node: Element) => {
      const box = node.getBoundingClientRect();
      at(box.left, box.bottom - 10);
    };
    return {
      onPointerMove: (event: PointerEvent) => at(event.clientX, event.clientY),
      onPointerLeave: () => setTip(null),
      // A tap, and Enter.
      onClick: (event: {currentTarget: Element; clientX: number; clientY: number}) => (event.clientX || event.clientY ? at(event.clientX, event.clientY) : under(event.currentTarget)),
      onFocus: (event: FocusEvent) => { if (event.target.matches(':focus-visible')) under(event.target); },
      onBlur: () => setTip(null),
    };
  };
  const about = (i: number) => point(groups[i].name, groupFacts(groups[i], disk.total), i);
  const facts = [
    `${disk.cleanups} ${disk.cleanups === 1 ? 'cleanup' : 'cleanups'}`,
    `${size(disk.per_cleanup)} per cleanup`,
    `${disk.days} ${disk.days === 1 ? 'day' : 'days'}`,
    `${size(disk.per_day)} per day`,
  ].join(' · ');
  const notes = [
    "Counted from the fleet's own log.",
    ...(whole.retired > 0 ? [`${size(whole.retired)} of removed worktrees has no record of kinds and counts as a whole.`] : []),
    ...(whole.swept > 0 ? [`${size(whole.swept)} is from disk sweeps that recorded no repository and no kind of data.`] : []),
    // A hub from before does not say which of its cuts are the counted-high ones.
    ...(!disk.older && disk.high > 0 ? [`${size(disk.high)} counts files shared with a package cache too, so the real number is lower.`] : []),
  ].join(' ');

  return (
    <>
      <Card maxWidth={920} padding={4} style={{background: 'radial-gradient(120% 90% at 0 0, var(--color-background-green), var(--color-background-card) 70%)'}}>
        <VStack gap={2}>
          <HStack gap={3} vAlign="center" hAlign="between" wrap="wrap">
            <Heading level={3}>Disk space cleared</Heading>
            <SegmentedControl label="Split by" value={by} onChange={value => { setBy(value as By); setTip(null); }}>
              {SPLITS.map(split => <SegmentedControlItem key={split.by} value={split.by} label={isNarrow ? split.short : split.label} />)}
            </SegmentedControl>
          </HStack>

          <HStack gap={2} vAlign="end" wrap="wrap">
            <span style={{fontSize: 'var(--font-size-2xl)', fontWeight: 700, lineHeight: 1.2, fontVariantNumeric: 'tabular-nums', backgroundImage: `linear-gradient(90deg, ${GREEN}, ${TEAL})`, backgroundClip: 'text', color: 'transparent'}}>
              {size(disk.total)}
            </span>
            {disk.since && <Text color="secondary">{`cleared on ${machines === 1 ? '1 machine' : `${machines} machines`} since ${dayName(disk.since.slice(0, 10))}`}</Text>}
          </HStack>
          {disk.older && <Text type="supporting" color="secondary">{`and up to ${size(disk.older.bytes)} before ${dayName(disk.older.before, false)}, counted with shared files`}</Text>}

          <div style={{display: 'grid', gridTemplateColumns: isNarrow ? 'minmax(0, 1fr)' : 'minmax(0, 1.2fr) minmax(0, 1fr)', gap: isNarrow ? 12 : 24, alignItems: 'end'}}>
            <VStack gap={0}>
              {groups.map((group, i) => (
                <button key={`${by} ${group.name}`} type="button" {...about(i)}
                  style={{...BARE, display: 'grid', gridTemplateColumns: '10px minmax(0, 1.4fr) minmax(0, 1fr) 68px 34px', gap: 8, alignItems: 'center', textAlign: 'left', padding: '1px 4px', borderRadius: 6, background: tip?.group === i ? RAIL : 'none', opacity: dim(i)}}>
                  <Swatch color={colorOf(groups, i)} />
                  <Text>{group.name}</Text>
                  <span aria-hidden="true" style={{display: 'block', height: 6, borderRadius: 3, background: RAIL, overflow: 'hidden'}}>
                    <span style={{display: 'block', height: '100%', borderRadius: 3, width: `${Math.max((100 * group.bytes) / disk.total, 0.6)}%`, background: colorOf(groups, i)}} />
                  </span>
                  <span style={{textAlign: 'right'}}><Text type="supporting" color="secondary" hasTabularNumbers>{size(group.bytes)}</Text></span>
                  <span style={{textAlign: 'right'}}><Text type="supporting" color="secondary" hasTabularNumbers>{share(group.bytes, disk.total)}</Text></span>
                </button>
              ))}
            </VStack>
            <Days columns={columns} groups={groups} point={point} dim={dim} />
          </div>

          <Text hasTabularNumbers>{facts}</Text>
          <Text type="supporting" color="secondary">{notes}</Text>
        </VStack>
        <VisuallyHidden as="div">
          <table>
            <caption>Disk space cleared by day (UTC)</caption>
            <thead>
              <tr><th scope="col">Day</th>{groups.map(g => <th key={g.name} scope="col">{g.name}</th>)}</tr>
            </thead>
            <tbody>
              {columns.filter(d => d.bytes).map(d => (
                <tr key={d.day}><th scope="row">{dayName(d.day)}</th>{groups.map(g => <td key={g.name}>{size(g.days[d.day] ?? 0)}</td>)}</tr>
              ))}
            </tbody>
          </table>
        </VisuallyHidden>
      </Card>
      {tip && <TipBox tip={tip} />}
    </>
  );
}
