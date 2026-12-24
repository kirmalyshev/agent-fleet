import type {ComponentProps} from 'react';
import {Icon} from '@astryxdesign/core/Icon';
import {Link} from '@astryxdesign/core/Link';
import {VisuallyHidden} from '@astryxdesign/core/VisuallyHidden';

/**
 * Astryx's external link, with the mark held to the last character: a long address wraps, and
 * `isExternalLink`'s own mark can then drop onto a line of its own.
 */
// Measurement only, change 4.
export function ExtLink({children, ...props}: Omit<ComponentProps<typeof Link>, 'children' | 'isExternalLink'> & {children: string}) {
  const characters = Array.from(children);
  const last = characters.pop();
  return (
    <Link {...props} target="_blank">
      {characters.join('')}
      <span style={{whiteSpace: 'nowrap'}}>
        {last}
        <Icon icon="externalLink" size="xsm" color="inherit" />
      </span>
      <VisuallyHidden>(opens in new tab)</VisuallyHidden>
    </Link>
  );
}
