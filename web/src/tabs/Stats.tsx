import {Skeleton} from '@astryxdesign/core/Skeleton';
import {Text} from '@astryxdesign/core/Text';
import {VStack} from '@astryxdesign/core/Layout';
import type {Field} from '../field.ts';
import type {Told} from '../freed.ts';
import {Page} from '../Page.tsx';
import {isSettled, useAsked} from '../useAsked.ts';
import {FieldCard} from './FieldCard.tsx';
import type {TabProps} from './tab.ts';

/** What the fleet did (#2573). Its rows carry titles and question texts, so they are never stored
 * in the browser; `/disk`'s numbers are. */
export function StatsTab({title, token}: TabProps) {
  const field = useAsked<Field>('/did/field', token, 300_000);
  const disk = useAsked<Told>('/disk', token, 60_000, true, true);
  return (
    <Page title={title} summary="What the fleet did.">
      <VStack gap={4}>
        {field ? <FieldCard field={field} disk={disk} />
          : isSettled('/did/field', token) ? <Text color="secondary">This hub does not say what the fleet did.</Text>
            : <Skeleton height={600} width="100%" />}
      </VStack>
    </Page>
  );
}
