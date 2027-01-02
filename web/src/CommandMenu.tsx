// Cmd/Ctrl+K: type to go somewhere or to do what needs no second question.
import {useEffect, useLayoutEffect, useMemo, useRef, type KeyboardEvent} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {CommandPalette, CommandPaletteFooter, CommandPaletteInput, useCommandPaletteContext} from '@astryxdesign/core/CommandPalette';
import {Icon} from '@astryxdesign/core/Icon';
import {HStack, StackItem} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import {Bot, ListChecks, LogOut, MessageCircleQuestion, Moon, type LucideIcon} from 'lucide-react';
import type {Tab} from './address.ts';
import {first, search, type Command} from './commands.ts';
import {Caps, Keys, Quiet} from './KeyHint.tsx';
import {OlderWait, useOlder} from './older.tsx';

type Item = {id: string; label: string; auxiliaryData: {group: string; command: Command}};

const item = (command: Command): Item => ({id: command.id, label: command.label, auxiliaryData: {group: command.group, command}});

/** The keys the menu itself takes; they are the library's, not the board's. */
const HINTS: [string[], string][] = [
  [['up', 'down'], 'Move'],
  [['enter'], 'Open'],
  [['escape'], 'Close'],
];

/** The field is the only one here and always has the focus: a ring around it says nothing. */
const noRing = (field: HTMLInputElement | null) => void (field && (field.style.outline = 'none'));

/** What was typed while the menu was still on its way (#2090): searched for once, as if typed here. */
function Typed({start}: {start: string}) {
  const palette = useCommandPaletteContext();
  const done = useRef(false);
  useEffect(() => {
    if (done.current || !palette || !start) return;
    // A tick later: opening, the palette searches for nothing after this has run.
    const soon = setTimeout(() => {
      done.current = true;
      palette.setSearch(start);
    });
    return () => clearTimeout(soon);
  }, [palette, start]);
  return null;
}

/**
 * Keeps a result marked, so Enter takes the first: the library marks none until an arrow, and
 * unmarks at each keystroke. Before the paint (#1788): a result on the screen with no mark would
 * take no Enter.
 */
function MarkFirst() {
  const palette = useCommandPaletteContext();
  useLayoutEffect(() => {
    if (palette && palette.highlightedIndex < 0 && palette.selectableItems.length) palette.setHighlightedIndex(0);
  }, [palette]);
  return null;
}

export function CommandMenu({
  isOpen,
  onOpenChange,
  all,
  icons,
  onRun,
  start = '',
}: {
  start?: string;
  isOpen: boolean;
  onOpenChange: (isOpen: boolean) => void;
  all: Command[];
  icons: Record<Tab, {icon: LucideIcon}>;
  onRun: (command: Command) => void;
}) {
  const {isMobile} = useAppShellMobile();
  // The older finished tasks join what it finds once they are here.
  const older = useOlder(isOpen);
  const isFailed = isOpen && !older.isHere && !!older.error;
  const source = useMemo(() => ({search: (query: string) => search(all, query).map(item), bootstrap: () => first(all).map(item)}), [all]);
  const iconOf = ({go}: Command) =>
    go.kind === 'tab' ? icons[go.tab].icon : go.kind === 'agent' || go.kind === 'talk' ? Bot : go.kind === 'task' ? ListChecks : go.kind === 'question' ? MessageCircleQuestion : go.kind === 'theme' ? Moon : LogOut;
  const render = ({auxiliaryData: {command}}: Item) => (
    <HStack gap={3} vAlign="center" width="100%">
      <Icon icon={iconOf(command)} size="sm" color="secondary" />
      <StackItem size="fill" style={{minWidth: 0}}>
        <Text maxLines={1} hasTruncateTooltip={false}>
          {command.label}
        </Text>
      </StackItem>
      {command.detail && (
        <Text type="supporting" color="secondary" maxLines={1} hasTruncateTooltip={false}>
          {command.detail}
        </Text>
      )}
      {command.key && !isMobile && (
        <Quiet>
          <Keys of={command.key} />
        </Quiet>
      )}
    </HStack>
  );
  return (
    <CommandPalette
      isOpen={isOpen}
      onOpenChange={onOpenChange}
      label="Command menu"
      searchSource={source}
      renderItem={render}
      input={
        <CommandPaletteInput
          label="Search the board"
          placeholder="Go to a tab, an agent, a task or a question…"
          endContent={
            <>
              <Typed start={start} />
              <MarkFirst />
            </>
          }
          ref={noRing}
          // A held Enter takes nothing from a menu it has only just met.
          onKeyDown={(event: KeyboardEvent) => event.key === 'Enter' && event.repeat && event.preventDefault()}
        />
      }
      // Its hints are keys too: none on a phone, none left in a closed menu.
      footer={
        isOpen && (!isMobile || isFailed) ? (
          <CommandPaletteFooter>
            {isFailed && <OlderWait older={older} />}
            {!isMobile && HINTS.map(([keys, said]) => (
              <HStack key={said} gap={2} vAlign="center">
                {keys.map(key => (
                  <Caps key={key} keys={key} />
                ))}
                <span>{said}</span>
              </HStack>
            ))}
          </CommandPaletteFooter>
        ) : (
          <></>
        )
      }
      emptySearchText="Nothing by that name"
      width={640}
      maxHeight={440}
      value=""
      onValueChange={id => {
        const hit = all.find(c => c.id === id);
        if (hit) onRun(hit);
      }}
    />
  );
}
