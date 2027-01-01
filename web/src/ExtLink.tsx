import type {ComponentProps} from 'react';
import {Icon} from '@astryxdesign/core/Icon';
import {Link} from '@astryxdesign/core/Link';
import {Text} from '@astryxdesign/core/Text';
import {VisuallyHidden} from '@astryxdesign/core/VisuallyHidden';
import {webUrl} from './inbox.ts';

/**
 * Astryx's external link, with the mark held to the last character: a long address wraps, and
 * `isExternalLink`'s own mark can then drop onto a line of its own. Agents write many of the
 * addresses: one that is no web address leaves the words without a link.
 * Always underlined: the mark alone left a link out of the board looking like text (#3277).
 */
export function ExtLink({children, ...props}: Omit<ComponentProps<typeof Link>, 'children' | 'isExternalLink' | 'hasUnderline'> & {children: string}) {
  if (!webUrl(props.href)) return props.type && props.type !== 'inherit' ? <Text type={props.type}>{children}</Text> : <>{children}</>;
  const characters = Array.from(children);
  const last = characters.pop();
  return (
    <Link {...props} hasUnderline target="_blank">
      {characters.join('')}
      <span style={{whiteSpace: 'nowrap'}}>
        {last}
        <Icon icon="externalLink" size="xsm" color="inherit" />
      </span>
      <VisuallyHidden>(opens in new tab)</VisuallyHidden>
    </Link>
  );
}
