// The head every tab has: its title, one line of plain words, and the filter on the right.
import type {ReactNode} from 'react';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Heading, Text} from '@astryxdesign/core/Text';
import {TextInput} from '@astryxdesign/core/TextInput';
import {Search} from 'lucide-react';
import {setFilter, useKept} from '../inboxStore.ts';

/** One filter for all tabs, as on the old board: the Inbox and the Kanban read the same one. */
export const useFilter = () => useKept().filter;

export function Page({title, description, children}: {title: string; description: string; children: ReactNode}) {
  const value = useFilter();
  return (
    <VStack gap={6}>
      <HStack gap={3} vAlign="center" wrap="wrap">
        <StackItem size="fill">
          <VStack gap={1}>
            <Heading level={1}>{title}</Heading>
            <Text color="secondary">{description}</Text>
          </VStack>
        </StackItem>
        <TextInput label="Filter" isLabelHidden placeholder="Filter" startIcon={Search} hasClear width={220} value={value} onChange={setFilter} />
      </HStack>
      {children}
    </VStack>
  );
}
