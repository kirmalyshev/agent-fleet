import type {ReactNode} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Heading, Text} from '@astryxdesign/core/Text';
import {TextInput} from '@astryxdesign/core/TextInput';
import {Search} from 'lucide-react';

/**
 * A tab's header, one line of plain words with the filter on the right, and what it shows. On a
 * phone the filter has a line of its own: the title's line ends in the light or dark button.
 */
export function Page({
  title,
  summary,
  filter,
  onFilter,
  children,
}: {
  title: string;
  summary: string;
  filter: string;
  onFilter: (filter: string) => void;
  children: ReactNode;
}) {
  const {isMobile} = useAppShellMobile();
  return (
    <VStack gap={6}>
      <HStack gap={3} vAlign="center" wrap="wrap">
        <StackItem size="fill">
          <VStack gap={1}>
            <Heading level={1}>{title}</Heading>
            <Text color="secondary">{summary}</Text>
          </VStack>
        </StackItem>
        <TextInput label="Filter" isLabelHidden placeholder="Filter" startIcon={Search} hasClear width={isMobile ? '100%' : 220} value={filter} onChange={onFilter} />
      </HStack>
      {children}
    </VStack>
  );
}
