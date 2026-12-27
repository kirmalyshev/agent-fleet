import {useMediaQuery} from '@astryxdesign/core/hooks';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {SegmentedControl, SegmentedControlItem} from '@astryxdesign/core/SegmentedControl';
import {Skeleton} from '@astryxdesign/core/Skeleton';
import {Text} from '@astryxdesign/core/Text';
import {useRef, useState, type ReactNode} from 'react';
import type {Did} from '../did.ts';
import {PERIODS, type Period, type Told} from '../freed.ts';
import {Page} from '../Page.tsx';
import {load, save, STATS_PERIOD} from '../storage.ts';
import {isSettled, oldSince, useAsked} from '../useAsked.ts';
import {DidCard} from './DidCard.tsx';
import {DiskCard} from './DiskCard.tsx';
import type {TabProps} from './tab.ts';
import type {Card as Tokens} from '../tokens.ts';
import {TokensCard} from './TokensCard.tsx';

const WHEN = new Intl.DateTimeFormat('en-GB', {day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit'});

/** A card's place: the card once there are numbers for it, and until then room of about its
 * height, so that the cards under it stay put (#2572). */
function Place({path, token, height, children}: {path: string; token: string; height: number; children: ReactNode}) {
  if (!children) return isSettled(path, token) ? null : <Skeleton height={height} width="100%" />;
  const old = oldSince(path, token);
  return (
    <>
      {!!old && <Text type="supporting" color="secondary">{`Numbers of ${WHEN.format(old)}, reading the new ones…`}</Text>}
      {children}
    </>
  );
}

/** The numbers of the fleet's own log (#2115). Nothing here is a list, so there is no filter. */
export function StatsTab({title, token}: TabProps) {
  const did = useAsked<Did>('/did', token, 300_000, true, true);
  const disk = useAsked<Told>('/disk', token, 60_000, true, true);
  const isNarrow = useMediaQuery('(max-width: 640px)');
  const [period, setPeriod] = useState<Period>(() => PERIODS.find(p => p.period === load(STATS_PERIOD))?.period ?? 'all');
  // The hub keeps 90 days of token counts: all it has.
  const days = period === 'all' ? 90 : Number(period);
  // Absent on a phone and from an older hub, which have no such path.
  const path = `/tokens?days=${days}`;
  const asked = useAsked<Tokens>(path, token, 60_000, true, true);
  // The card of the period before stays until this one answers: it says itself from when it counts.
  const before = useRef<Tokens | null>(null);
  if (asked || isSettled(path, token)) before.current = asked;
  const tokens = before.current;
  return (
    <Page title={title} summary="What the fleet did, and the disk space it cleared.">
      <VStack gap={4}>
        <HStack>
          <SegmentedControl label="Period" value={period} onChange={value => { setPeriod(value as Period); save(STATS_PERIOD, value); }}>
            {PERIODS.map(p => <SegmentedControlItem key={p.period} value={p.period} label={p.label} />)}
          </SegmentedControl>
        </HStack>
        {!did && <Text color="secondary">{isSettled('/did', token) ? 'This hub does not say what the fleet did.' : 'Reading the log…'}</Text>}
        <Place path="/did" token={token} height={isNarrow ? 1000 : 460}>{did && <DidCard did={did} period={period} />}</Place>
        <Place path={path} token={token} height={isNarrow ? 900 : 530}>{tokens && <TokensCard told={tokens} />}</Place>
        <Place path="/disk" token={token} height={400}>{disk && <DiskCard told={disk} period={period} />}</Place>
      </VStack>
    </Page>
  );
}
