import {Card} from '@astryxdesign/core/Card';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Heading, Text} from '@astryxdesign/core/Text';
import {useMediaQuery} from '@astryxdesign/core/hooks';
import {count, offWords, partialWords, priceNote, starred, type Card as Told} from '../tokens.ts';
import {COLORS, RAIL, Swatch} from './chart.tsx';

const DAY_MS = 86_400_000;
const date = (day: number) => new Date(day).toLocaleDateString('en-GB', {day: 'numeric', month: 'short', timeZone: 'UTC'});

/** Every day from the first counted to the last, one without a count among them. */
function everyDay({from, to, days}: Told) {
  const counted = new Map(days.map(d => [Date.parse(d.day), d.output]));
  const first = Date.parse(from);
  return Array.from({length: (Date.parse(to) - first) / DAY_MS + 1}, (_, i) => ({day: first + i * DAY_MS, output: counted.get(first + i * DAY_MS) ?? []}));
}

/** The tokens of the period the tab shows (#1721). Output and input are never added together. */
export function TokensCard({told}: {told: Told}) {
  const isNarrow = useMediaQuery('(max-width: 640px)');
  const bars = everyDay(told);
  const sum = (output: number[]) => output.reduce((a, b) => a + b, 0);
  const top = Math.max(1, ...bars.map(d => sum(d.output)));
  const most = Math.max(1, ...told.leads.map(l => l.output ?? 0));
  const why = partialWords([told.total, ...told.leads, ...told.tasks]);
  const big = (n: number | null, said: string) => (
    <HStack gap={2} vAlign="end">
      <Heading level={2}>{starred(n, told.total)}</Heading>
      <Text type="supporting" color="secondary">{`${said}, since ${date(Date.parse(told.from))}`}</Text>
    </HStack>
  );
  return (
    <Card maxWidth={920} padding={4}>
      <VStack gap={3}>
        <Heading level={3}>Tokens</Heading>
        <HStack gap={5} wrap="wrap">
          {big(told.total.output, 'output')}
          {big(told.total.input, 'all input')}
          {told.priced && (
            <HStack gap={2} vAlign="end">
              <Heading level={2}>{told.total.price}</Heading>
              <Text type="supporting" color="secondary">{`list price, since ${date(Date.parse(told.from))}`}</Text>
            </HStack>
          )}
        </HStack>
        {told.priced && (
          <VStack gap={0.5}>
            <Text type="supporting" color="secondary">{priceNote(told.priced)}</Text>
            {told.total.off && <Text type="supporting" color="secondary">{`${offWords(told.total.off)}.`}</Text>}
          </VStack>
        )}
        <div style={{display: 'grid', gridTemplateColumns: isNarrow ? 'minmax(0, 1fr)' : 'minmax(0, 1fr) minmax(0, 1fr)', gap: isNarrow ? 16 : 24}}>
          <VStack gap={1.5}>
            <Heading level={4}>Output a day, by model</Heading>
            <div role="list" aria-label="Output a day" style={{display: 'flex', alignItems: 'stretch', gap: bars.length > 40 ? 1 : 4, height: 116}}>
              {bars.map(({day, output}) => {
                const said = `${date(day)}: ${output.length ? told.models.flatMap((m, i) => (output[i] ? [`${m.model} ${count(output[i])}`] : [])).join(', ') || 'no output' : 'nothing counted'}`;
                return (
                  <span key={day} role="listitem" aria-label={said} title={said} style={{flex: 1, minWidth: 0, display: 'flex', flexDirection: 'column-reverse', gap: 2}}>
                    {output.map((n, m) => n > 0 && <span key={m} style={{display: 'block', height: `${(100 * n) / top}%`, background: COLORS[m]}} />)}
                  </span>
                );
              })}
            </div>
            <HStack hAlign="between">
              <Text type="supporting" color="secondary">{date(Date.parse(told.from))}</Text>
              <Text type="supporting" color="secondary">{date(Date.parse(told.to))}</Text>
            </HStack>
            <HStack gap={3} wrap="wrap">
              {told.models.map((m, i) => (
                <HStack key={m.model} gap={1.5} vAlign="center">
                  <Swatch color={COLORS[i]!} />
                  <Text type="supporting" wordBreak="break-word">{`${m.model} ${count(m.output)}${m.price ? ` · ${m.price}` : ''}`}</Text>
                </HStack>
              ))}
            </HStack>
          </VStack>
          {told.leads.length > 0 && (
            <VStack gap={1.5}>
              <Heading level={4}>Output by lead, with the team</Heading>
              <Text type="supporting" color="secondary">The rows nest: a lead’s row holds the leads under it, so they do not add up.</Text>
              {told.leads.map(lead => (
                <div key={lead.id} style={{display: 'grid', gridTemplateColumns: !told.priced ? 'minmax(0, 1fr) minmax(0, 1.6fr) 72px' : isNarrow ? 'minmax(0, 96px) minmax(0, 1fr) 48px 96px' : 'minmax(0, 1fr) minmax(0, 1.4fr) 72px 104px', gap: 8, alignItems: 'center'}}>
                  <Text wordBreak="break-word">{lead.name}</Text>
                  <span aria-hidden="true" style={{display: 'block', height: 6, background: RAIL}}>
                    <span style={{display: 'block', height: '100%', width: `${(100 * (lead.output ?? 0)) / most}%`, background: COLORS[0]}} />
                  </span>
                  <Text type="supporting" color="secondary">{starred(lead.output, lead)}</Text>
                  {told.priced && <Text type="supporting" style={{textAlign: 'end'}}>{lead.price}</Text>}
                </div>
              ))}
            </VStack>
          )}
        </div>
        {told.tasks.length > 0 && (
          <VStack gap={told.priced && isNarrow ? 3 : 1} style={{borderTop: '1px solid var(--color-border)', paddingTop: 12}}>
            <Heading level={4}>The tasks that wrote the most</Heading>
            {told.tasks.map(task => (
              <div key={task.id} style={{display: 'grid', gridTemplateColumns: told.priced && !isNarrow ? 'minmax(0, 1fr) auto auto auto' : 'minmax(0, 1fr) auto auto', columnGap: 8}}>
                <Text wordBreak="break-word">{task.name}</Text>
                <Text style={{textAlign: 'end'}}>{starred(task.output, task).replace(/^(\S+)/, '$1 out')}</Text>
                <Text color="secondary" style={{textAlign: 'end', minWidth: 64}}>{`${count(task.input)} in`}</Text>
                {told.priced && <Text style={isNarrow ? {gridColumn: '1 / -1'} : {textAlign: 'end', width: 104}}>{task.price}</Text>}
              </div>
            ))}
          </VStack>
        )}
        {why && <Text type="supporting" color="secondary">{why}</Text>}
      </VStack>
    </Card>
  );
}
