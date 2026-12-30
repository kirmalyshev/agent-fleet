import {Skeleton} from '@astryxdesign/core/Skeleton';
import {Text} from '@astryxdesign/core/Text';
import {VStack} from '@astryxdesign/core/Layout';
import {useState} from 'react';
import {daysOf, type Field, type View} from '../field.ts';
import type {Told} from '../freed.ts';
import {kindsOf, type Names} from '../names.ts';
import {daysSaid, overviewOf, type Did} from '../overview.ts';
import {Page} from '../Page.tsx';
import {askError, askStatus, isSettled, useAsked} from '../useAsked.ts';
import {FieldCard} from './FieldCard.tsx';
import {goTo, NamesCard} from './NamesCard.tsx';
import {OverviewBoxes} from './Overview.tsx';
import type {TabProps} from './tab.ts';

const NAMES = '/did/names?days=7';

/** What use the fleet was, and what it did (#2573, #2725). Its rows carry titles and question texts, so they are never stored
 * in the browser; `/disk`'s numbers are. */
export function StatsTab({title, token}: TabProps) {
  const field = useAsked<Field>('/did/field', token, 300_000);
  const did = useAsked<Did>('/did', token, 300_000);
  const names = useAsked<Names>(NAMES, token, 300_000);
  const [view, setView] = useState<View>('work');
  const disk = useAsked<Told>('/disk', token, 60_000, true, true);
  // The boxes come at once, not one by one: they wait for each answer, or for its failure.
  const isReady = field && (did || isSettled('/did', token)) && (disk || isSettled('/disk', token));
  const overview = did && field && overviewOf(did, field, disk);
  // A hub from before the lists has no card of them, and its boxes lead nowhere.
  const kinds = field && names ? kindsOf(names, field, did?.kinds?.periods.find(period => period.days === 7)) : [];
  const places = new Set([...kinds.map(kind => kind.id), 'tokens']);
  const go = (to: string) => {
    if (to === 'tokens') setView('tokens');
    goTo(to);
  };
  // Only a hub that has no such address is an older one.
  const refused = askStatus('/did/field', token) === 404
    ? 'This hub is older than this page. Update it to see what the fleet did.'
    : `The hub says: ${askError('/did/field', token) ?? 'no answer'}. Asking again.`;
  // An older hub has no such numbers, and says so by its 404; any other failure is said.
  const failed = !did && askStatus('/did', token) !== 404;
  const noNames = !names && isSettled(NAMES, token) && askStatus(NAMES, token) !== 404;
  return (
    <Page title={title} summary={field ? daysSaid(field.from, field.to) : undefined}>
      <VStack gap={4}>
        {isReady ? <>{overview && <OverviewBoxes overview={overview} places={places} go={go} />}{failed && <Text color="secondary">{`What use the fleet was cannot be said now. The hub says: ${askError('/did', token) ?? 'no answer'}. Asking again.`}</Text>}<FieldCard field={field} disk={disk} view={view} setView={setView} /><NamesCard kinds={kinds} today={field.to} days={daysOf(field.from, field.to).length} token={token} />{noNames && <Text color="secondary">{`What was done by name cannot be shown now. The hub says: ${askError(NAMES, token) ?? 'no answer'}. Asking again.`}</Text>}</>
          : !field && isSettled('/did/field', token) ? <Text color="secondary">{refused}</Text>
            : <Skeleton height={600} width="100%" />}
      </VStack>
    </Page>
  );
}
