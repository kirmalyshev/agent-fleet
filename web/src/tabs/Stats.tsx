import {HStack, VStack} from '@astryxdesign/core/Layout';
import {SegmentedControl, SegmentedControlItem} from '@astryxdesign/core/SegmentedControl';
import {Text} from '@astryxdesign/core/Text';
import {useRef, useState} from 'react';
import type {Did} from '../did.ts';
import {PERIODS, type Period, type Told} from '../freed.ts';
import {Page} from '../Page.tsx';
import {load, save, STATS_PERIOD} from '../storage.ts';
import {isSettled, useAsked} from '../useAsked.ts';
import {DidCard} from './DidCard.tsx';
import {DiskCard} from './DiskCard.tsx';
import type {TabProps} from './tab.ts';
import type {Card as Tokens} from '../tokens.ts';
import {TokensCard} from './TokensCard.tsx';

/** The numbers of the fleet's own log (#2115). Nothing here is a list, so there is no filter. */
export function StatsTab({title, token}: TabProps) {
  const did = useAsked<Did>('/did', token, 300_000);
  const disk = useAsked<Told>('/disk', token, 60_000);
  const [period, setPeriod] = useState<Period>(() => PERIODS.find(p => p.period === load(STATS_PERIOD))?.period ?? 'all');
  // The hub keeps 90 days of token counts: all it has.
  const days = period === 'all' ? 90 : Number(period);
  // Absent on a phone and from an older hub, which have no such path.
  const path = `/tokens?days=${days}`;
  const asked = useAsked<Tokens>(path, token, 60_000);
  // The card of the period before stays until this one answers: it says itself from when it counts.
  const before = useRef<Tokens | null>(null);
  if (asked || isSettled(path, token)) before.current = asked;
  const tokens = before.current;
  // The card below waits for the one above, which would push it down under a reader.
  const isAsked = isSettled('/did', token);
  return (
    <Page title={title} summary="What the fleet did, and the disk space it cleared.">
      <VStack gap={4}>
        <HStack>
          <SegmentedControl label="Period" value={period} onChange={value => { setPeriod(value as Period); save(STATS_PERIOD, value); }}>
            {PERIODS.map(p => <SegmentedControlItem key={p.period} value={p.period} label={p.label} />)}
          </SegmentedControl>
        </HStack>
        {did && <DidCard did={did} period={period} />}
        {!did && <Text color="secondary">{isAsked ? 'This hub does not say what the fleet did.' : 'Reading the log…'}</Text>}
        {isAsked && tokens && <TokensCard told={tokens} />}
        {isAsked && disk && <DiskCard told={disk} period={period} />}
      </VStack>
    </Page>
  );
}
