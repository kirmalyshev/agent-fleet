// The card of the disk space the fleet cleared (#1715): the total, a square for every 5 GB, the
// split by repository, kind of data or machine, a column a day and four numbers. A square, a row
// or a day pointed at, focused or tapped shows its details and dims the other groups.
import {Card} from '@astryxdesign/core/Card';
import {useMediaQuery} from '@astryxdesign/core/hooks';
import {Icon} from '@astryxdesign/core/Icon';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {SegmentedControl, SegmentedControlItem} from '@astryxdesign/core/SegmentedControl';
import {Heading, Text} from '@astryxdesign/core/Text';
import {VisuallyHidden} from '@astryxdesign/core/VisuallyHidden';
import {Ship} from 'lucide-react';
import {useEffect, useLayoutEffect, useRef, useState, type CSSProperties, type KeyboardEvent, type PointerEvent, type FocusEvent} from 'react';
import {dayColumns, dayName, groupFacts, groupsOf, NOT_RECORDED, share, size, SPLITS, squaresOf, type By, type Disk, type Group, unrecorded} from '../freed.ts';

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

const Swatch = ({color, size: side = 16}: {color: string; size?: number}) => (
  <span aria-hidden="true" style={{display: 'block', width: side, height: side, borderRadius: side / 3, background: color, flexShrink: 0}} />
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
      <div role="group" aria-label={`Freed a day; the largest day ${size(top)}`} style={{display: 'flex', alignItems: 'stretch', gap: columns.length > 30 ? 1 : 4, height: 130}}>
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

export function DiskCard({disk}: {disk: Disk}) {
  const [by, setBy] = useState<By>('repo');
  const [tip, setTip] = useState<Tip | null>(null);
  const isNarrow = useMediaQuery('(max-width: 640px)');
  useEffect(() => {
    const hide = (event: globalThis.KeyboardEvent) => { if (event.key === 'Escape') setTip(null); };
    addEventListener('keydown', hide);
    return () => removeEventListener('keydown', hide);
  }, []);
  if (!disk.since || !disk.cuts?.length) return null;

  const groups = groupsOf(disk.cuts, by);
  const whole = unrecorded(disk.cuts);
  const {unit, cells} = squaresOf(groups);
  const columns = dayColumns(disk, groups);
  const machines = new Set(disk.cuts.map(c => c.host)).size;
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
  const tiles: [string, string][] = [
    [String(disk.cleanups), 'cleanups'],
    [size(disk.per_cleanup), 'per cleanup'],
    [String(disk.days), disk.days === 1 ? 'day' : 'days'],
    [size(disk.per_day), 'per day'],
  ];

  return (
    <>
      <Card maxWidth={920} padding={isNarrow ? 4 : 8} style={{background: 'radial-gradient(120% 90% at 0 0, var(--color-background-green), var(--color-background-card) 70%)'}}>
        <VStack gap={5}>
          <HStack gap={3} vAlign="center">
            <div style={{display: 'grid', placeItems: 'center', width: 48, height: 48, borderRadius: 12, background: 'var(--color-data-gray-5)', color: '#fff', flexShrink: 0}}>
              <Icon icon={Ship} size="lg" color="inherit" />
            </div>
            <StackItem size="fill">
              <VStack gap={0}>
                <Heading level={2}>Disk space cleared</Heading>
                <Text color="secondary">by the fleet</Text>
              </VStack>
            </StackItem>
            {!isNarrow && <Text color="secondary">{dayName(new Date().toISOString().slice(0, 10))}</Text>}
          </HStack>

          <VStack gap={1}>
            <div style={{alignSelf: 'flex-start', fontSize: 'clamp(56px, 13vw, 104px)', fontWeight: 700, lineHeight: 1, letterSpacing: '-.03em', fontVariantNumeric: 'tabular-nums', backgroundImage: `linear-gradient(90deg, ${GREEN}, ${TEAL})`, backgroundClip: 'text', color: 'transparent'}}>
              {size(disk.total)}
            </div>
            <Text type="large">{`cleared on ${machines === 1 ? '1 machine' : `${machines} machines`} since ${dayName(disk.since.slice(0, 10))}`}</Text>
          </VStack>

          <VStack gap={3}>
            <SegmentedControl label="Split by" value={by} onChange={value => { setBy(value as By); setTip(null); }}>
              {SPLITS.map(split => <SegmentedControlItem key={split.by} value={split.by} label={isNarrow ? split.short : split.label} />)}
            </SegmentedControl>
            {/* For the eye and the pointer: the rows under it say the same. */}
            <div aria-hidden="true" style={{display: 'grid', gridTemplateColumns: `repeat(${isNarrow ? 20 : 40}, 1fr)`, gap: isNarrow ? 4 : 5}}>
              {cells.map((g, i) => (
                <div key={i} data-square={g === null ? '' : groups[g].name} {...(g === null ? {} : about(g))}
                  style={{aspectRatio: '1', borderRadius: 4, background: g === null ? RAIL : colorOf(groups, g), opacity: g === null ? 1 : dim(g)}} />
              ))}
            </div>
            <HStack gap={2} vAlign="center">
              <Swatch color="var(--color-data-neutral)" size={14} />
              <Text color="secondary">{`= ${unit / 1e9} GB`}</Text>
            </HStack>
            <VStack gap={0.5}>
              {groups.map((group, i) => (
                <button key={`${by} ${group.name}`} type="button" {...about(i)}
                  style={{...BARE, display: 'grid', gridTemplateColumns: isNarrow ? '16px minmax(0, 1fr) 76px 44px' : '16px minmax(0, 1.4fr) 2fr 90px 48px', gap: 12, alignItems: 'center', textAlign: 'left', padding: '8px 4px', borderRadius: 10, background: tip?.group === i ? RAIL : 'none', opacity: dim(i)}}>
                  <Swatch color={colorOf(groups, i)} />
                  <Text type="large">{group.name}</Text>
                  {!isNarrow && (
                    <span aria-hidden="true" style={{display: 'block', height: 10, borderRadius: 5, background: RAIL, overflow: 'hidden'}}>
                      <span style={{display: 'block', height: '100%', borderRadius: 5, width: `${Math.max((100 * group.bytes) / disk.total, 0.6)}%`, background: colorOf(groups, i)}} />
                    </span>
                  )}
                  <span style={{textAlign: 'right'}}><Text color="secondary" hasTabularNumbers>{size(group.bytes)}</Text></span>
                  <span style={{textAlign: 'right'}}><Text color="secondary" hasTabularNumbers>{share(group.bytes, disk.total)}</Text></span>
                </button>
              ))}
            </VStack>
          </VStack>

          <VStack gap={2}>
            <Heading level={3}>By day</Heading>
            <Days columns={columns} groups={groups} point={point} dim={dim} />
          </VStack>

          <div style={{display: 'grid', gridTemplateColumns: `repeat(${isNarrow ? 2 : 4}, minmax(0, 1fr))`, gap: 14}}>
            {tiles.map(([value, label]) => (
              <div key={label} style={{background: 'var(--color-background-card)', border: '1px solid var(--color-border)', borderRadius: 14, padding: isNarrow ? '14px 12px' : '18px 20px'}}>
                <VStack gap={0}>
                  <div style={{fontSize: isNarrow ? 24 : 30, fontWeight: 700, lineHeight: 1.2, whiteSpace: 'nowrap', fontVariantNumeric: 'tabular-nums'}}>{value}</div>
                  <Text color="secondary">{label}</Text>
                </VStack>
              </div>
            ))}
          </div>

          <Text type="supporting" color="secondary">
            {"Counted from the fleet's own log."}
            {whole.retired > 0 && ` ${size(whole.retired)} of removed worktrees has no record of kinds and counts as a whole.`}
            {whole.swept > 0 && ` ${size(whole.swept)} is from disk sweeps that recorded no repository and no kind of data.`}
            {disk.high > 0 && ` ${size(disk.high)} was counted before files shared with a package cache were left out: it counts shared files too, so the real number is lower.`}
          </Text>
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
