import type {ReactNode} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Heading, Text} from '@astryxdesign/core/Text';
import {Filter} from './Filter.tsx';
import {TitleStart} from './StartNew.tsx';

/**
 * A tab's header, one line of plain words with the filter on the right, and what it shows. On a
 * phone the filter has a line of its own: the title's line ends in the corner's buttons.
 */
export function Page({
  title,
  summary,
  under,
  filter,
  onFilter,
  aside,
  children,
}: {
  title: string;
  summary?: string;
  /** Right under the line, before a phone's filter. */
  under?: ReactNode;
  /** Left out, with `onFilter`, by a page with nothing to filter. */
  filter?: string;
  onFilter?: (filter: string) => void;
  /** A switch of the whole page, where another has its filter. */
  aside?: ReactNode;
  children: ReactNode;
}) {
  const {isMobile} = useAppShellMobile();
  return (
    <VStack gap={6}>
      <HStack gap={3} vAlign="start" wrap="wrap">
        <StackItem size="fill" style={{flexBasis: 0, minWidth: 180}}>
          <VStack gap={1}>
            {/* The phone's corner buttons lie over the end of this line (`Frame.tsx`). */}
            <div style={{paddingInlineEnd: 'var(--corner-room, 0px)'}}>
              <Heading level={1}>{title}</Heading>
            </div>
            {summary && <Text color="secondary">{summary}</Text>}
            {under}
          </VStack>
        </StackItem>
        {onFilter && <Filter width={isMobile ? '100%' : 220} value={filter ?? ''} onChange={onFilter} />}
        {aside}
        <TitleStart />
      </HStack>
      {children}
    </VStack>
  );
}
