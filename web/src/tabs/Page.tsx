// The head every tab has: its title, one line of plain words, and the filter on the right.
import {useSyncExternalStore, type ReactNode} from 'react';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Heading, Text} from '@astryxdesign/core/Text';
import {TextInput} from '@astryxdesign/core/TextInput';
import {Search} from 'lucide-react';

// One filter for all tabs, as on the old board.
let filter = '';
const listeners = new Set<() => void>();
const subscribe = (listener: () => void) => {
  listeners.add(listener);
  return () => listeners.delete(listener);
};
const setFilter = (next: string) => {
  filter = next;
  listeners.forEach(listener => listener());
};
export const useFilter = () => useSyncExternalStore(subscribe, () => filter);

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
