// `?`: every key of the board, read from the table.
import type {CSSProperties} from 'react';
import {Dialog, DialogHeader} from '@astryxdesign/core/Dialog';
import {HStack, Layout, LayoutContent, VStack} from '@astryxdesign/core/Layout';
import {Heading, Text} from '@astryxdesign/core/Text';
import {Keys, Quiet} from './KeyHint.tsx';
import {KEYS} from './keys.ts';
import {PANEL, useEntrance} from './overlay.ts';

/** Two columns of about one height: the tabs' long group alone, the short ones beside it. */
const COLUMNS = [['Go to'], ['Anywhere', 'In a list', 'On a question', 'In a terminal', 'In Panes']];

/** The title in the face of the text, not of the board's headings. */
const FACE = {'--font-family-heading': 'var(--font-family-body)'} as CSSProperties;

export function KeyList({isOpen, onOpenChange}: {isOpen: boolean; onOpenChange: (isOpen: boolean) => void}) {
  const ref = useEntrance(isOpen);
  return (
    <Dialog ref={ref} isOpen={isOpen} aria-label="Keyboard shortcuts" onOpenChange={onOpenChange} width={720} maxHeight="85dvh" style={{...PANEL, ...FACE}}>
      {/* Drawn only while open, so no key sits on the page unseen. */}
      {isOpen && (
        <Layout
          padding={6}
          header={<DialogHeader title="Keyboard shortcuts" onOpenChange={onOpenChange} />}
          content={
            <LayoutContent>
              {/* One column on a narrow window. */}
            <div style={{display: 'grid', gridTemplateColumns: 'repeat(auto-fit, minmax(280px, 1fr))', columnGap: 40, alignItems: 'start', paddingBlockStart: 'var(--spacing-3)'}}>
              {COLUMNS.map(column => (
                <VStack key={column[0]} gap={6}>
                  {column.map(group => (
                    <VStack key={group} gap={0}>
                      <Heading level={5} accessibilityLevel={3} color="secondary" style={{paddingBlockEnd: 'var(--spacing-1)'}}>
                        {group}
                      </Heading>
                      {KEYS.filter(k => k.group === group).map(key => (
                        <HStack key={key.label} gap={3} hAlign="between" vAlign="center" style={{minHeight: 32}}>
                          <Text>{key.label}</Text>
                          <Quiet>
                            <Keys of={key} />
                          </Quiet>
                        </HStack>
                      ))}
                    </VStack>
                  ))}
                </VStack>
              ))}
            </div>
          </LayoutContent>
          }
        />
      )}
    </Dialog>
  );
}
