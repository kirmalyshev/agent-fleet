// The page's side of the late part (#2090): what stands where it is not yet.
import type {ComponentProps} from 'react';
import {Button} from '@astryxdesign/core/Button';
import {HStack} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import {useLate, type Late, type State} from './loadLate.ts';

/** Said in the place of what is on its way. */
export function Loading({what, error}: {what: string; error: State['error']}) {
  return (
    <HStack gap={2} vAlign="center" wrap="wrap" role="status" data-late="">
      <Text type="supporting" color="secondary">
        {error === 'other-build' ? `The hub serves a newer or older page. Reload to see ${what}.` : error ? `${what} did not load. Trying again.` : `Loading ${what}…`}
      </Text>
      {error === 'other-build' && <Button size="sm" label="Reload" onClick={() => location.reload()} />}
    </HStack>
  );
}

/** A picture over the page. Opened before its code is there, it opens once it is. */
export function Lightbox(props: ComponentProps<Late['Lightbox']>) {
  const {late, error} = useLate(!!props.isOpen);
  if (late) return <late.Lightbox {...props} />;
  return props.isOpen ? <Loading what="the picture" error={error} /> : null;
}
