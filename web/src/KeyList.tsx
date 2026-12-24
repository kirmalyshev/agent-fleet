// `?`: every key of the board, read from the table.
import {Dialog, DialogHeader} from '@astryxdesign/core/Dialog';
import {HStack, Layout, LayoutContent, VStack} from '@astryxdesign/core/Layout';
import {Heading, Text} from '@astryxdesign/core/Text';
import {Keys, Quiet} from './KeyHint.tsx';
import {KEYS} from './keys.ts';
import {PANEL, useEntrance} from './overlay.ts';

const GROUPS = [...new Set(KEYS.map(k => k.group))];

export function KeyList({isOpen, onOpenChange}: {isOpen: boolean; onOpenChange: (isOpen: boolean) => void}) {
  const ref = useEntrance(isOpen);
  return (
    <Dialog ref={ref} isOpen={isOpen} aria-label="Keyboard shortcuts" onOpenChange={onOpenChange} width={720} maxHeight="85dvh" style={PANEL}>
      {/* Drawn only while open, so no key sits on the page unseen. */}
      {isOpen && (
        <Layout
          header={<DialogHeader title="Keyboard shortcuts" onOpenChange={onOpenChange} />}
          content={
            <LayoutContent>
              {/* Two columns where there is room, each group whole. */}
              <div style={{columns: '2 280px', columnGap: 40}}>
                {GROUPS.map(group => (
                  <VStack key={group} gap={0} style={{breakInside: 'avoid', paddingBlockEnd: 24}}>
                    <Heading level={5} style={{paddingBlockEnd: 'var(--spacing-1)'}} accessibilityLevel={3} color="secondary">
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
              </div>
            </LayoutContent>
          }
        />
      )}
    </Dialog>
  );
}
