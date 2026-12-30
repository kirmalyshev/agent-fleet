import {SegmentedControl, SegmentedControlItem} from '@astryxdesign/core/SegmentedControl';
import {Skeleton} from '@astryxdesign/core/Skeleton';
import {Text} from '@astryxdesign/core/Text';
import {VStack} from '@astryxdesign/core/Layout';
import {useMediaQuery} from '@astryxdesign/core/hooks';
import {useState} from 'react';
import type {Field, View} from '../field.ts';
import type {Told} from '../freed.ts';
import {kindsOf, mostOf, type Names} from '../names.ts';
import {cardsFrom, daysIn, daysSaid, fromOf, hasDays, overviewOf, periodOf, type Did, type Span} from '../overview.ts';
import {Page} from '../Page.tsx';
import {askError, askStatus, isSettled, useAsked} from '../useAsked.ts';
import {FieldCard} from './FieldCard.tsx';
import {goTo, KindRows, NamesCard} from './NamesCard.tsx';
import {OverviewBoxes} from './Overview.tsx';
import type {TabProps} from './tab.ts';

/** The most days the squares show. */
const SQUARES = 30;

/** What use the fleet was, and what it did (#2573, #2725). Its rows carry titles and question texts, so they are never stored
 * in the browser; `/disk`'s numbers are. */
export function StatsTab({title, board, token}: TabProps) {
  const [span, setSpan] = useState<Span>('7');
  const days = daysIn(span);
  const FIELD = span === '7' ? '/did/field' : `/did/field?days=${SQUARES}`;
  const NAMES = `/did/names${days ? `?days=${days}` : ''}`;
  const field = useAsked<Field>(FIELD, token, 300_000);
  const did = useAsked<Did>('/did', token, 300_000);
  const names = useAsked<Names>(NAMES, token, 300_000);
  const [view, setView] = useState<View>('work');
  const disk = useAsked<Told>('/disk', token, 60_000, true, true);
  // The boxes come at once, not one by one: they wait for each answer, or for its failure.
  const isReady = field && (did || isSettled('/did', token)) && (disk || isSettled('/disk', token));
  const overview = did && field && overviewOf(did, field, disk, span);
  // A hub from before the lists has no card of them, and its boxes lead nowhere.
  const kinds = field && names ? kindsOf(names, field.to, periodOf(did, span), did ? cardsFrom(did, field, span) : undefined) : [];
  const most = field && mostOf(names, field.to);
  const narrow = useMediaQuery('(max-width: 640px)');
  // On the first day the boxes say it all. A hub with no boxes always has its squares.
  const isDrawn = !!field && (!overview || hasDays(field));
  const places = new Set([...kinds.map(kind => kind.id), ...(isDrawn ? ['tokens'] : [])]);
  const go = (to: string) => {
    if (to === 'tokens') setView('tokens');
    goTo(to);
  };
  // An older hub counts seven days alone.
  const hasSpans = periodOf(did, '7')?.merged !== undefined;
  const said = (f: Field) => (span !== 'all' ? daysSaid(f.from, f.to) : did ? `Since ${daysSaid(fromOf(did, f, span), fromOf(did, f, span))}` : 'All days');
  // Only a hub that has no such address is an older one.
  const refused = askStatus(FIELD, token) === 404
    ? 'This hub is older than this page. Update it to see what the fleet did.'
    : `The hub says: ${askError(FIELD, token) ?? 'no answer'}. Asking again.`;
  // An older hub has no such numbers, and says so by its 404; any other failure is said.
  const failed = !did && askStatus('/did', token) !== 404;
  const noNames = !names && isSettled(NAMES, token) && askStatus(NAMES, token) !== 404;
  return (
    <Page title={title} summary={field ? said(field) : undefined} aside={hasSpans && <Spans span={span} setSpan={setSpan} />}>
      <VStack gap={4}>
        {isReady ? <>{overview && <OverviewBoxes overview={overview} since={did.kinds?.since?.log} findings={board.findings} places={places} go={go} />}{failed && <Text color="secondary">{`What use the fleet was cannot be said now. The hub says: ${askError('/did', token) ?? 'no answer'}. Asking again.`}</Text>}{isDrawn && <FieldCard field={field} disk={disk} most={most && <KindRows key={`most ${days}`} kind={most} today={field.to} days={days} token={token} narrow={narrow} />} note={span === 'all' ? `The squares and what stands under them show the last ${SQUARES} days.` : undefined} view={view} setView={setView} />}<NamesCard kinds={kinds} today={field.to} days={days} token={token} />{noNames && <Text color="secondary">{`What was done by name cannot be shown now. The hub says: ${askError(NAMES, token) ?? 'no answer'}. Asking again.`}</Text>}</>
          : !field && isSettled(FIELD, token) ? <Text color="secondary">{refused}</Text>
            : <Skeleton height={600} width="100%" />}
      </VStack>
    </Page>
  );
}

function Spans({span, setSpan}: {span: Span; setSpan: (span: Span) => void}) {
  return (
    <SegmentedControl label="The days" value={span} onChange={value => setSpan(value as Span)}>
      <SegmentedControlItem value="7" label="7 days" />
      <SegmentedControlItem value="30" label="30 days" />
      <SegmentedControlItem value="all" label="All" />
    </SegmentedControl>
  );
}
