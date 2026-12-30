import {Skeleton} from '@astryxdesign/core/Skeleton';
import {Text} from '@astryxdesign/core/Text';
import {VStack} from '@astryxdesign/core/Layout';
import type {Field} from '../field.ts';
import type {Told} from '../freed.ts';
import {daysSaid, overviewOf, type Did} from '../overview.ts';
import {Page} from '../Page.tsx';
import {askError, askStatus, isSettled, useAsked} from '../useAsked.ts';
import {FieldCard} from './FieldCard.tsx';
import {OverviewBoxes} from './Overview.tsx';
import type {TabProps} from './tab.ts';

/** What use the fleet was, and what it did (#2573, #2725). Its rows carry titles and question texts, so they are never stored
 * in the browser; `/disk`'s numbers are. */
export function StatsTab({title, token}: TabProps) {
  const field = useAsked<Field>('/did/field', token, 300_000);
  const did = useAsked<Did>('/did', token, 300_000);
  const disk = useAsked<Told>('/disk', token, 60_000, true, true);
  // The boxes come at once, not one by one: they wait for each answer, or for its failure.
  const isReady = field && (did || isSettled('/did', token)) && (disk || isSettled('/disk', token));
  const overview = did && field && overviewOf(did, field, disk);
  // Only a hub that has no such address is an older one.
  const refused = askStatus('/did/field', token) === 404
    ? 'This hub is older than this page. Update it to see what the fleet did.'
    : `The hub says: ${askError('/did/field', token) ?? 'no answer'}. Asking again.`;
  // An older hub has no such numbers, and says so by its 404; any other failure is said.
  const failed = !did && askStatus('/did', token) !== 404;
  return (
    <Page title={title} summary={field ? daysSaid(field.from, field.to) : undefined}>
      <VStack gap={4}>
        {isReady ? <>{overview && <OverviewBoxes overview={overview} />}{failed && <Text color="secondary">{`What use the fleet was cannot be said now. The hub says: ${askError('/did', token) ?? 'no answer'}. Asking again.`}</Text>}<FieldCard field={field} disk={disk} /></>
          : !field && isSettled('/did/field', token) ? <Text color="secondary">{refused}</Text>
            : <Skeleton height={600} width="100%" />}
      </VStack>
    </Page>
  );
}
