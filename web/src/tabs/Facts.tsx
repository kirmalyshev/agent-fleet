// A tab's numbers, as one quiet row of facts.
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Link} from '@astryxdesign/core/Link';
import {MetadataList, MetadataListItem} from '@astryxdesign/core/MetadataList';
import {Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import type {Fact} from '../rest.ts';

/** 44 px to tap, over the label and the gap: the number stands on the line of the other values. */
const TARGET = {display: 'inline-block', minWidth: 44, paddingBlock: 'calc((44px - 1lh) / 2)', marginBlock: 'calc((1lh - 44px) / 2)'} as const;

export function Facts({facts}: {facts: Fact[]}) {
  const {isMobile} = useAppShellMobile();
  if (!facts.length) return null;
  return (
    <MetadataList orientation="horizontal">
      {facts.map(fact => (
        <MetadataListItem key={fact.label} label={fact.label}>
          {fact.href ? (
            // A number that opens a list is a link, in the colour it stands out with.
            <Link href={fact.href} hasUnderline style={{...(fact.standsOut && {color: `var(--color-text-${fact.standsOut})`}), ...(isMobile && TARGET)}}>
              {fact.value}
            </Link>
          ) : fact.standsOut ? (
            <Token size="sm" color={fact.standsOut} label={fact.value} />
          ) : (
            <Text hasTabularNumbers>{fact.value}</Text>
          )}
        </MetadataListItem>
      ))}
    </MetadataList>
  );
}
