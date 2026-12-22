// The old board's number tiles, as one quiet row of facts.
import {MetadataList, MetadataListItem} from '@astryxdesign/core/MetadataList';
import {Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import type {Fact} from '../rest.ts';

export function Facts({facts}: {facts: Fact[]}) {
  if (!facts.length) return null;
  return (
    <MetadataList orientation="horizontal">
      {facts.map(fact => (
        <MetadataListItem key={fact.label} label={fact.label}>
          {fact.standsOut ? <Token size="sm" color={fact.standsOut} label={fact.value} /> : <Text hasTabularNumbers>{fact.value}</Text>}
        </MetadataListItem>
      ))}
    </MetadataList>
  );
}
