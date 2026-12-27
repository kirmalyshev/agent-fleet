import {Skeleton} from '@astryxdesign/core/Skeleton';
import {Text} from '@astryxdesign/core/Text';
import {VStack} from '@astryxdesign/core/Layout';
import type {Field} from '../field.ts';
import type {Told} from '../freed.ts';
import {Page} from '../Page.tsx';
import {askError, askStatus, isSettled, useAsked} from '../useAsked.ts';
import {FieldCard} from './FieldCard.tsx';
import type {TabProps} from './tab.ts';

/** What the fleet did (#2573). Its rows carry titles and question texts, so they are never stored
 * in the browser; `/disk`'s numbers are. */
export function StatsTab({title, token}: TabProps) {
  const field = useAsked<Field>('/did/field', token, 300_000);
  const disk = useAsked<Told>('/disk', token, 60_000, true, true);
  // Only a hub that has no such address is an older one.
  const refused = askStatus('/did/field', token) === 404
    ? 'This hub is older than this page. Update it to see what the fleet did.'
    : `The hub says: ${askError('/did/field', token) ?? 'no answer'}. Asking again.`;
  return (
    <Page title={title}>
      <VStack gap={4}>
        {field ? <FieldCard field={field} disk={disk} />
          : isSettled('/did/field', token) ? <Text color="secondary">{refused}</Text>
            : <Skeleton height={600} width="100%" />}
      </VStack>
    </Page>
  );
}
