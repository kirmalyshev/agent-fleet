// A tab's numbers, as one quiet row of facts.
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Link} from '@astryxdesign/core/Link';
import {MetadataList, MetadataListItem} from '@astryxdesign/core/MetadataList';
import {Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import type {Fact} from '../rest.ts';

export function Facts({facts}: {facts: Fact[]}) {
  const {isMobile} = useAppShellMobile();
  if (!facts.length) return null;
  return (
    <MetadataList orientation="horizontal">
      {facts.map(fact => (
        <MetadataListItem key={fact.label} label={fact.label}>
          {fact.standsOut ? (
            <Token size="sm" color={fact.standsOut} label={fact.value} href={fact.href} style={fact.href && isMobile ? {height: 44, minWidth: 44, justifyContent: 'center', alignItems: 'center'} : undefined} />
          ) : fact.href ? (
            <Link href={fact.href} hasUnderline style={isMobile ? {display: 'inline-flex', alignItems: 'center', justifyContent: 'center', minHeight: 44, minWidth: 44} : undefined}>
              {fact.value}
            </Link>
          ) : (
            <Text hasTabularNumbers>{fact.value}</Text>
          )}
        </MetadataListItem>
      ))}
    </MetadataList>
  );
}
