// The card of the disk space the fleet cleared (#1715): the total, a column a day, the numbers
// under it, and the same days as a table for a screen reader.
import {Card} from '@astryxdesign/core/Card';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Heading, Text} from '@astryxdesign/core/Text';
import {VisuallyHidden} from '@astryxdesign/core/VisuallyHidden';
import {useState, type KeyboardEvent} from 'react';
import {dayColumns, dayName, diskFacts, size, type Disk} from '../freed.ts';
import {Facts} from './Facts.tsx';

const RETIRED = 'var(--color-data-categorical-blue)';
const SWEPT = 'var(--color-data-categorical-orange)';
const HEIGHT = 120;

const Legend = ({color, label, bytes, total}: {color: string; label: string; bytes: number; total: number}) => (
  <HStack gap={1.5} vAlign="center">
    <svg width={10} height={10} aria-hidden="true"><rect width={10} height={10} rx={2} fill={color} /></svg>
    <Text hasTabularNumbers>{`${label} ${size(bytes)}, ${Math.round((bytes / total) * 100)}%`}</Text>
  </HStack>
);

const sizes = (d: {day: string; retired: number; swept: number}) =>
  `${dayName(d.day)}: ${size(d.retired + d.swept)}, worktrees ${size(d.retired)}, sweeps ${size(d.swept)}`;

/** Room above the highest column for its size. */
const LABEL = 18;

/**
 * Widths in percent, so the drawing fits a phone as it is; heights and gaps in pixels. A day's
 * sizes show under the drawing while its column is pointed at or focused; one column takes Tab,
 * the arrows go to the others.
 */
function Days({days}: {days: ReturnType<typeof dayColumns>}) {
  const [shown, setShown] = useState<number | null>(null);
  const [stop, setStop] = useState(days.length - 1);
  const totals = days.map(d => d.retired + d.swept);
  const top = Math.max(1, ...totals);
  const highest = totals.indexOf(top);
  const step = 100 / days.length;
  // The smallest day still shows.
  const tall = (bytes: number) => (bytes ? Math.max(2, (bytes / top) * HEIGHT) : 0);
  const move = (event: KeyboardEvent<SVGGElement>, from: number) => {
    const to = from + (event.key === 'ArrowRight' ? 1 : event.key === 'ArrowLeft' ? -1 : 0);
    if (to === from || to < 0 || to >= days.length) return;
    event.preventDefault();
    (event.currentTarget.parentElement!.querySelectorAll<SVGGElement>('g')[to]).focus();
  };
  const day = shown === null ? undefined : days[shown];
  // At an edge the label of the highest column would run out of the drawing.
  const middle = (highest + 0.5) * step;
  const anchor = middle < 10 ? 'start' : middle > 90 ? 'end' : 'middle';
  return (
    <VStack gap={1}>
      <svg width="100%" height={HEIGHT + LABEL} role="group" aria-label={`Freed a day; the largest day ${size(top)}`}>
        {highest >= 0 && (
          <text x={`${anchor === 'start' ? highest * step : anchor === 'end' ? (highest + 1) * step : middle}%`} y={12} textAnchor={anchor} fontSize={12} fill="var(--color-text-primary)">
            {size(top)}
          </text>
        )}
        {days.map((d, i) => (
          <g key={d.day} role="img" aria-label={sizes(d)} tabIndex={i === Math.min(stop, days.length - 1) ? 0 : -1}
            onFocus={() => { setShown(i); setStop(i); }} onBlur={() => setShown(null)}
            onPointerEnter={() => setShown(i)} onPointerLeave={() => setShown(null)} onKeyDown={event => move(event, i)}>
            <rect x={`${i * step}%`} width={`${step}%`} y={0} height={HEIGHT + LABEL} fill="transparent" />
            <rect x={`${i * step + step * 0.15}%`} width={`${step * 0.7}%`} y={LABEL + HEIGHT - tall(d.retired)} height={tall(d.retired)} fill={RETIRED} />
            <rect x={`${i * step + step * 0.15}%`} width={`${step * 0.7}%`} y={LABEL + HEIGHT - tall(d.retired) - tall(d.swept) - (d.retired && d.swept ? 2 : 0)} height={tall(d.swept)} fill={SWEPT} />
          </g>
        ))}
      </svg>
      <HStack hAlign="between">
        <Text type="supporting" color="secondary">{dayName(days[0].day)}</Text>
        {days.length > 1 && <Text type="supporting" color="secondary">{dayName(days[days.length - 1].day)}</Text>}
      </HStack>
      <Text type="supporting" hasTabularNumbers color={day ? 'primary' : 'secondary'}>
        {day ? sizes(day) : 'Point at a column, or focus it, for its day.'}
      </Text>
    </VStack>
  );
}

export function DiskCard({disk}: {disk: Disk}) {
  if (!disk.since) return null;
  const days = dayColumns(disk);
  return (
    <Card>
      <VStack gap={3}>
        <Heading level={2}>Disk space cleared</Heading>
        <VStack gap={0.5}>
          <Text type="display-2" hasTabularNumbers>{size(disk.total)}</Text>
          <Text color="secondary">{`since ${dayName(disk.since.slice(0, 10))}`}</Text>
        </VStack>
        <HStack gap={4} wrap="wrap">
          <Legend color={RETIRED} label="Removed worktrees" bytes={disk.retired} total={disk.total} />
          <Legend color={SWEPT} label="Disk sweeps" bytes={disk.swept} total={disk.total} />
        </HStack>
        {days.length > 0 && <Days days={days} />}
        <Facts facts={diskFacts(disk)} />
        {disk.high > 0 && (
          <Text type="supporting" color="secondary">
            {`${size(disk.high)} of it was counted with files a package cache still held, so that part is a little too high.`}
          </Text>
        )}
      </VStack>
      <VisuallyHidden as="div">
        <table>
          <caption>Disk space cleared by day (UTC)</caption>
          <thead>
            <tr><th scope="col">Day</th><th scope="col">Removed worktrees</th><th scope="col">Disk sweeps</th></tr>
          </thead>
          <tbody>
            {Object.entries(disk.by_day).map(([day, d]) => (
              <tr key={day}><th scope="row">{dayName(day)}</th><td>{size(d.retired)}</td><td>{size(d.swept)}</td></tr>
            ))}
          </tbody>
        </table>
      </VisuallyHidden>
    </Card>
  );
}
