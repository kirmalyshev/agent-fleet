// The card of the disk space the fleet cleared (#1715): the total, a column a day, the numbers
// under it, and the same days as a table for a screen reader.
import {Card} from '@astryxdesign/core/Card';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Heading, Text} from '@astryxdesign/core/Text';
import {VisuallyHidden} from '@astryxdesign/core/VisuallyHidden';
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

/** Widths in percent, so the drawing fits a phone as it is; heights and gaps in pixels. */
function Days({days}: {days: ReturnType<typeof dayColumns>}) {
  const top = Math.max(1, ...days.map(d => d.retired + d.swept));
  const step = 100 / days.length;
  // The smallest day still shows.
  const tall = (bytes: number) => (bytes ? Math.max(2, (bytes / top) * HEIGHT) : 0);
  return (
    <svg width="100%" height={HEIGHT} role="img" aria-label={`Freed a day; the largest day ${size(top)}`}>
      {days.map((d, i) => (
        <g key={d.day}>
          <title>{`${dayName(d.day)}: worktrees ${size(d.retired)}, sweeps ${size(d.swept)}`}</title>
          <rect x={`${i * step + step * 0.15}%`} width={`${step * 0.7}%`} y={HEIGHT - tall(d.retired)} height={tall(d.retired)} fill={RETIRED} />
          <rect x={`${i * step + step * 0.15}%`} width={`${step * 0.7}%`} y={HEIGHT - tall(d.retired) - tall(d.swept) - (d.retired && d.swept ? 2 : 0)} height={tall(d.swept)} fill={SWEPT} />
        </g>
      ))}
    </svg>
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
        <VStack gap={1}>
          <Days days={days} />
          {days.length > 0 && (
            <HStack hAlign="between">
              <Text type="supporting" color="secondary">{dayName(days[0].day)}</Text>
              {days.length > 1 && <Text type="supporting" color="secondary">{dayName(days[days.length - 1].day)}</Text>}
            </HStack>
          )}
        </VStack>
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
