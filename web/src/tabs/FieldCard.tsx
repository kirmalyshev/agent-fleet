// The Stats tab's field (#2573): a square each of what the fleet did in the last seven days, day
// by day, in one of four views and split by team or by project, and three tiles that each open
// their examples. The sums and the words are in `field.ts`.
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {useMediaQuery} from '@astryxdesign/core/hooks';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {SegmentedControl, SegmentedControlItem} from '@astryxdesign/core/SegmentedControl';
import {Heading, Text} from '@astryxdesign/core/Text';
import {VisuallyHidden} from '@astryxdesign/core/VisuallyHidden';
import {useLayoutEffect, useRef, useState, type KeyboardEvent, type ReactNode} from 'react';
import {colorsOf, daysOf, groupsOf, itemsOf, marksOf, said, shapeOf, show, tilesOf, total, VIEWS, type By, type Field, type Group, type Mark, type Spent, type Tile, type View} from '../field.ts';
import {dayName, type Told} from '../freed.ts';
import {count} from '../tokens.ts';
import {idOf} from './NamesCard.tsx';
import {BARE, RAIL, Swatch, TipBox, useTip, type Point} from './chart.tsx';

/** The height the columns of the days come nearest to, and the least width of a day's label. */
const HIGH = 320;
const LABEL = 40;
const BETWEEN = 14;
/** From this many days on they stand close, and every fifth has its label. */
const MANY = 10;
const CLOSE = 6;
/** The side of a square on a phone. */
const SMALL = 11;
/** The examples a tile shows before it is asked for all of them. */
const SHOWN = 20;

function useWidth() {
  const box = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(0);
  useLayoutEffect(() => {
    const seen = new ResizeObserver(([entry]) => setWidth(entry.contentRect.width));
    seen.observe(box.current!);
    return () => seen.disconnect();
  }, []);
  return {box, width};
}

/** Every day as tall as the others: the rows whose field comes nearest to `HIGH` at this width. */
function fit(counts: number[], width: number, gap: number) {
  const isMany = counts.length > MANY;
  const [least, between] = isMany ? [0, CLOSE] : [LABEL, BETWEEN];
  let best = {rows: 16, side: SMALL, off: Infinity};
  for (let rows = 4; rows <= 60; rows++) {
    const columns = counts.map(n => Math.max(1, Math.ceil(n / rows)));
    const across = (side: number) => columns.reduce((all, c) => all + Math.max(least, c * (side + gap) - gap), between * (counts.length - 1));
    let low = 0;
    let high = 40;
    for (let k = 0; k < 30; k++) {
      const mid = (low + high) / 2;
      if (across(mid) <= width) low = mid;
      else high = mid;
    }
    const off = Math.abs(rows * (low + gap) - HIGH);
    if (low > 3 && off < best.off) best = {rows, side: low, off};
  }
  return best;
}

/** One square takes Tab; the arrows, Home and End go to the others. */
function move(event: KeyboardEvent<HTMLDivElement>) {
  const squares = [...event.currentTarget.querySelectorAll<HTMLElement>('[data-square]')];
  const from = squares.indexOf(event.target as HTMLElement);
  if (from < 0) return;
  const to = {ArrowRight: from + 1, ArrowDown: from + 1, ArrowLeft: from - 1, ArrowUp: from - 1, Home: 0, End: squares.length - 1}[event.key];
  if (to === undefined) return;
  event.preventDefault();
  const next = squares[Math.max(0, Math.min(to, squares.length - 1))];
  squares.forEach(square => (square.tabIndex = square === next ? 0 : -1));
  next.focus();
}

type Frame = {groups: Group[]; narrow: boolean; point: Point; dim: (group: number) => number; pick: (mark: Mark) => void};

// Our own marks, buttons and table: the library has no square that small and no legend chip that
// dims the field.
function Square({mark, side, first, frame}: {mark: Mark; side: number; first: boolean; frame: Frame}) {
  const {groups, narrow, point, dim, pick} = frame;
  const group = groups[mark.group];
  const tip = point(mark.title, [['Day', dayName(mark.day, false)], ['', group.name]], mark.group);
  const shared = {
    'data-square': true, tabIndex: first ? 0 : -1, 'aria-label': `${mark.title}, ${group.name}, ${dayName(mark.day, false)}`,
    style: {...BARE, display: 'block', width: side, height: side, background: group.color, opacity: dim(mark.group), cursor: mark.url || narrow ? 'pointer' : 'default'},
    // A finger has no pointer to hold over a square: the tap shows its name, and a link there.
    ...tip,
    ...(narrow ? {onPointerMove: undefined, onClick: (event: {preventDefault: () => void}) => { event.preventDefault(); pick(mark); }} : mark.url ? {onClick: undefined} : null),
  };
  return mark.url
    ? <a {...shared} href={mark.url} {...(mark.url.startsWith('#') ? null : {target: '_blank', rel: 'noreferrer'})} />
    : <button {...shared} type="button" />;
}

function Days({view, days, today, frame}: {view: View; days: string[]; today: string; frame: Frame}) {
  const {box, width} = useWidth();
  const {groups, narrow} = frame;
  const marks = days.map(day => marksOf(view, day, groups));
  const gap = narrow ? 2 : 3;
  const {rows, side} = fit(marks.map(m => m.length), width, gap);
  const firstDay = marks.findIndex(m => m.length);
  const isMany = days.length > MANY;
  return (
    <div ref={box} onKeyDown={move} style={{display: 'flex', flexDirection: narrow ? 'column' : 'row', alignItems: 'flex-start', gap: narrow ? 10 : isMany ? CLOSE : BETWEEN, minWidth: 0, overflowX: 'auto'}}>
      {width > 0 && marks.map((list, i) => {
        const day = days[i];
        const when = day === today ? 'today' : dayName(day, false);
        const amount = show(view, total(groups.flatMap(g => g.items.filter(item => item.day === day))));
        const wide = Math.max(1, Math.ceil(list.length / rows)) * (side + gap) - gap;
        return (
          <VStack key={day} gap={1}>
            {narrow && <Text type="supporting" color="secondary" hasTabularNumbers>{`${when} · ${amount}`}</Text>}
            <div role="group" aria-label={`${when}: ${shapeOf(view, day, groups) || 'nothing'}`}
              style={narrow
                ? {display: 'flex', flexWrap: 'wrap', gap, width}
                : {display: 'grid', gridAutoFlow: 'column', gridTemplateRows: `repeat(${rows}, ${side}px)`, gridAutoColumns: side, gap, width: wide}}>
              {list.map((mark, k) => <Square key={k} mark={mark} side={narrow ? SMALL : side} first={i === firstDay && k === 0} frame={frame} />)}
            </div>
            {!narrow && isMany && (
              // Counted back from today, whose label is always there. It may be wider than its day.
              <div style={{width: wide, height: 20, whiteSpace: 'nowrap', ...((days.length - 1 - i) % 5 === 0 && i === days.length - 1 ? {display: 'flex', justifyContent: 'flex-end'} : {})}}>
                {(days.length - 1 - i) % 5 === 0 && <Text type="supporting" color="secondary">{when}</Text>}
              </div>
            )}
            {!narrow && !isMany && (
              <div style={{width: Math.max(LABEL, wide), whiteSpace: 'nowrap'}}>
                <VStack gap={0}>
                  <Text type="supporting" color="secondary">{wide > 60 || day === today ? when : String(Number(day.slice(8)))}</Text>
                  <Text type="supporting" hasTabularNumbers>{amount}</Text>
                </VStack>
              </div>
            )}
          </VStack>
        );
      })}
    </div>
  );
}

/** The tapped square's name, on a phone. */
function Panel({mark, group, close}: {mark: Mark; group: string; close: () => void}) {
  return (
    <div role="dialog" aria-label="The square" style={{position: 'fixed', left: 8, right: 8, bottom: 'calc(72px + env(safe-area-inset-bottom))', zIndex: 10, padding: 16, background: 'var(--color-background-popover)', border: '1px solid var(--color-border-emphasized)'}}>
      <VStack gap={2}>
        <Text weight="bold" wordBreak="break-word">{mark.title}</Text>
        <Text color="secondary">{`${dayName(mark.day, false)} · ${group}`}</Text>
        <HStack hAlign="between">
          {mark.url ? <Link hasUnderline style={{display: 'inline-flex', alignItems: 'center', minHeight: 44}} href={mark.url} {...(mark.url.startsWith('#') ? null : {target: '_blank', rel: 'noreferrer'})}>Open</Link> : <span />}
          <Button label="Close" variant="ghost" size="sm" onClick={close} />
        </HStack>
      </VStack>
    </div>
  );
}

function TileCard({tile, isOpen, toggle}: {tile: Tile; isOpen: boolean; toggle: () => void}) {
  const [isAll, setAll] = useState(false);
  return (
    <Card padding={4}>
      <VStack gap={1}>
        <Text color="secondary">{tile.title}</Text>
        <span style={{fontSize: 40, fontWeight: 700, lineHeight: 1.15, fontVariantNumeric: 'tabular-nums'}}>{tile.big}</span>
        <Text>{tile.said}</Text>
        <HStack>
          <Link type="supporting" hasUnderline href="#stats" aria-expanded={isOpen} onClick={event => (event.preventDefault(), toggle())}>{isOpen ? 'Hide the examples' : 'Show the examples'}</Link>
        </HStack>
        {tile.better && <Text type="supporting">{tile.better}</Text>}
        {isOpen && (
          <ul aria-label={`${tile.title}: examples`} style={{margin: 0, padding: 0, listStyle: 'none'}}>
            {(isAll ? tile.examples : tile.examples.slice(0, SHOWN)).map((e, i) => (
              <li key={i} style={{borderTop: '1px solid var(--color-border)', paddingBlock: 6}}>
                <VStack gap={0}>
                  {e.url ? <Link href={e.url} target="_blank" rel="noreferrer"><Text wordBreak="break-word">{e.name}</Text></Link> : <Text wordBreak="break-word">{e.name}</Text>}
                  <Text type="supporting" color="secondary">{e.note}</Text>
                </VStack>
              </li>
            ))}
          </ul>
        )}
        {isOpen && !isAll && tile.examples.length > SHOWN && (
          <HStack><Button label={`Show all ${tile.examples.length}`} variant="ghost" size="sm" onClick={() => setAll(true)} /></HStack>
        )}
      </VStack>
    </Card>
  );
}

/** `view` is the page's, so that a number above can open its own. */
export function FieldCard({field, disk, note, most, view, setView}: {field: Field; /** Under the view of the tokens. */ most?: ReactNode; disk: Told | null; /** Said when the page is about more days. */ note?: string; view: View; setView: (view: View) => void}) {
  const [last, setLast] = useState(view);
  const [split, setSplit] = useState<By>('team');
  const [only, setOnly] = useState<number | null>(null);
  const [picked, pick] = useState<Mark | null>(null);
  const [opened, setOpened] = useState<string | null>(null);
  const {tip, setTip, point} = useTip();
  const narrow = useMediaQuery('(max-width: 640px)');

  const all = itemsOf(field, disk);
  // A disk cleanup has a repository and no team. A hub with no `/disk` gets no such view.
  const by: By = view === 'disk' ? 'project' : split;
  const views = VIEWS.filter(v => v.view !== 'disk' || all.disk.length > 0);
  const items = all[view];
  const groups = groupsOf(items, by, colorsOf(all, by));
  const pointed = tip?.group ?? only;
  const dim = (group: number) => (pointed === null || pointed === group ? 1 : 0.22);
  const reset = () => { setTip(null); setOnly(null); pick(null); };
  if (last !== view) {
    setLast(view);
    reset();
  }

  const week = daysOf(field.from, field.to);
  // A day before the disk was measured is not a day nothing was cleared.
  const measured = disk?.measured?.since?.slice(0, 10);
  const days = view === 'disk' && measured ? week.filter(day => day >= measured) : week;
  const {tokens} = field;
  const splits = by === 'team' ? tokens.teams : tokens.projects;
  const splitOf = (group: Group) => (group.key === undefined ? undefined : splits.find(s => s.name === group.key));
  const since = view === 'disk' ? measured : field.since[view === 'work' ? 'changes' : view];
  const period = since && since > field.from ? `since ${dayName(since, false)}` : `in the last ${week.length} days`;
  const about = VIEWS.find(v => v.view === view)!;
  const tiles = tilesOf(field);
  const cut = Object.entries(field.left_out ?? {}).map(([list, n]) => `${n} ${list}`);

  return (
    <VStack gap={3}>
      <Card padding={narrow ? 4 : 6} id={idOf('tokens')} tabIndex={-1} style={{scrollMarginTop: 72, outline: 'none'}}>
        <VStack gap={4}>
          <HStack gap={3} vAlign="end" wrap="wrap">
            <Heading level={3} accessibilityLevel={2}>Day by day</Heading>
            {note && <Text color="secondary">{note}</Text>}
          </HStack>
          <HStack gap={2} wrap="wrap">
            <SegmentedControl label="What is counted" layout={narrow ? 'fill' : 'hug'} size={narrow ? 'sm' : 'md'} value={view} onChange={value => { setView(value as View); }}>
              {views.map(v => <SegmentedControlItem key={v.view} value={v.view} label={(narrow && v.short) || v.label} />)}
            </SegmentedControl>
            {view !== 'disk' && (
              <SegmentedControl label="Split by" value={split} onChange={value => { setSplit(value as By); reset(); }}>
                <SegmentedControlItem value="team" label="By team" />
                <SegmentedControlItem value="project" label="By project" />
              </SegmentedControl>
            )}
          </HStack>
          {view === 'tokens' && tokens.total.price && <Text>{`List price: ${tokens.total.price}`}</Text>}
          <Days key={view} view={view} days={days} today={field.to} frame={{groups, narrow, point, dim, pick}} />
          <HStack gap={4} vAlign="center" wrap="wrap">
            {groups.map((group, g) => {
              const spent = view === 'tokens' ? splitOf(group) : undefined;
              // A team's or a project's price stands here alone, beside its models.
              const priced = (s: Spent) => `${count(s.output)}${s.price ? ` · ${s.price}` : ''}`;
              const facts: [string, string][] = spent ? [...spent.models.map(m => [m.model, priced(m)] as [string, string]), ['In all', priced(spent)]] : [];
              return (
                <button key={group.name} type="button" style={{...BARE, display: 'flex', alignItems: 'center', gap: 8, opacity: dim(g), background: only === g ? RAIL : 'none', cursor: 'pointer'}}
                  {...(facts.length ? point(group.name, facts, g) : {onPointerEnter: () => setOnly(g), onPointerLeave: () => setOnly(null), onClick: () => setOnly(only === g ? null : g)})}>
                  <Swatch color={group.color} />
                  <Text>{group.name}</Text>
                  <Text color="secondary" hasTabularNumbers>{show(view, group.total)}</Text>
                </button>
              );
            })}
          </HStack>
          <Text color="secondary">
            {[since && since > field.from ? `Counted since ${dayName(since, false)}.` : '', about.one, view === 'tokens' ? 'Tokens are the pieces of text an AI reads and writes.' : '', by === 'team' ? 'A team is named after the agent that leads it.' : '',
              !groups.length ? '' : narrow ? 'Tap one for its name.' : view === 'work' ? 'Point at one for its name, press it to open.' : view === 'questions' ? 'Point at one for its text.' : '',
              cut.length ? `Too many to draw them all: ${cut.join(', ')} left out, the oldest or shortest.` : ''].filter(Boolean).join(' ')}
          </Text>
          {view === 'tokens' && tokens.total.price && <Text type="supporting" color="secondary">A list price is not a bill: a subscription does not pay by token. “At least”: some of it has no price.</Text>}
          {view === 'tokens' && most}
        </VStack>
        <VisuallyHidden as="div">
          <table>
            <caption>{`${about.label} by day (UTC)`}</caption>
            <thead><tr><th scope="col">Day</th><th scope="col">{by === 'team' ? 'By team' : 'By project'}</th></tr></thead>
            <tbody>{days.map(day => <tr key={day}><th scope="row">{dayName(day)}</th><td>{shapeOf(view, day, groups) || 'nothing'}</td></tr>)}</tbody>
          </table>
        </VisuallyHidden>
        <VisuallyHidden as="div">{`${said(view, view === 'tokens' ? tokens.total.output : total(items))} ${period}`}</VisuallyHidden>
      </Card>
      {tiles.length > 0 && (
        <div style={{display: 'grid', gridTemplateColumns: narrow ? 'minmax(0, 1fr)' : `repeat(${tiles.length}, minmax(0, 1fr))`, gap: 12, alignItems: 'start'}}>
          {tiles.map(tile => <TileCard key={tile.title} tile={tile} isOpen={opened === tile.title} toggle={() => setOpened(opened === tile.title ? null : tile.title)} />)}
        </div>
      )}
      {tip && <TipBox tip={tip} />}
      {picked && narrow && <Panel mark={picked} group={groups[picked.group]?.name ?? ''} close={() => pick(null)} />}
    </VStack>
  );
}
