// Start new (#1535): the button on every tab's title line, and the window it opens.
import {createContext, useContext, useEffect, useRef, useState} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Dialog} from '@astryxdesign/core/Dialog';
import {Icon} from '@astryxdesign/core/Icon';
import {IconButton} from '@astryxdesign/core/IconButton';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import {useToast} from '@astryxdesign/core/Toast';
import {Plus, X} from 'lucide-react';
import type {Board} from './board.ts';
import {GiveTask} from './GiveTask.tsx';
import {Caps} from './KeyHint.tsx';
import {keyFor} from './keys.ts';
import {openStartNew, setOpener} from './opener.ts';
import {PANEL, useEntrance} from './overlay.ts';
import {useSeen} from './seen.ts';

const ASKS = 'What should the fleet do?';
/**
 * How long after the window a phone's toast comes (#1683). One that comes while the dimming still
 * lies over the page leaves Safari's status bar and bottom area dimmed until a reload. In the
 * iPhone simulator 100, 400 and 1000 ms all left them normal.
 */
const TOAST_AFTER_MS = 400;

export {openStartNew};

export function StartButton() {
  const {isMobile} = useAppShellMobile();
  return (
    <Button
      label="Start new"
      variant="primary"
      icon={<Icon icon={Plus} />}
      endContent={isMobile ? undefined : <Caps keys={keyFor('start')!.press[0]} />}
      onClick={openStartNew}
    />
  );
}

/** Whether a tab's title line has the button: not where the page is the prompt already. */
export const HasStart = createContext(false);

/** The button on a computer's title line; a phone has it beside light or dark. */
export function TitleStart() {
  const {isMobile} = useAppShellMobile();
  return useContext(HasStart) && !isMobile ? <StartButton /> : null;
}

/** The window, mounted once: it stays when the button under it goes. */
export function StartNew({given, skew, isPromptPage}: {given: NonNullable<Board['given']>; skew: number; isPromptPage: boolean}) {
  const {isMobile} = useAppShellMobile();
  const [isOpen, setOpen] = useState(false);
  const ref = useEntrance(isOpen);
  const toast = useToast();
  // With a phone's keyboard up, the window has what is seen above it.
  const covered = useSeen();
  const seen = isMobile ? covered : null;
  useEffect(() => {
    // Where the page is the prompt, its field: a window over it would be a second one.
    setOpener(() => (isPromptPage ? document.querySelector<HTMLTextAreaElement>('[data-give-task] textarea')?.focus() : setOpen(true)));
    return () => setOpener(undefined);
  }, [isPromptPage]);
  // The window does not list what was sent: it goes, and says where the task went.
  const isSaid = useRef(true);
  const onSent = () => {
    isSaid.current = false;
    setOpen(false);
  };
  // Counted from when the window has left the page, however long a slow page takes for that.
  useEffect(() => {
    if (isOpen || isSaid.current) return;
    isSaid.current = true;
    const say = () => void toast({body: 'Sent to the coordinator. The Inbox follows it.'});
    // Not dropped when this goes with its tab: the task was sent all the same.
    if (isMobile) setTimeout(say, TOAST_AFTER_MS);
    else say();
  }, [isOpen, isMobile, toast]);
  if (!isOpen) return null;
  return (
    <Dialog
      ref={ref}
      isOpen
      purpose="form"
      aria-label={ASKS}
      onOpenChange={setOpen}
      width={720}
      padding={0}
      // In the upper third. A phone's keyboard covers the lower half: at the top, Send in reach.
      position={isMobile ? {top: (seen?.top ?? 0) + 8, start: 16} : {top: '18vh', start: 'max(16px, calc(50vw - 360px))'}}
      maxHeight={seen ? seen.height - 16 : undefined}
      style={PANEL}>
      {/* On a phone the title row and the footer stay, and what is between them scrolls. */}
      <VStack gap={0} style={isMobile ? {minHeight: 0} : undefined}>
        <GiveTask
          given={given}
          skew={skew}
          isPrompt
          isDialog
          onSent={onSent}
          titleRow={send => (
            <HStack gap={2} hAlign="between" vAlign="center" style={{padding: '12px 12px 0 20px', flexShrink: 0}}>
              <StackItem size="fill" style={{minWidth: 0}}>
                <Text type="supporting" color="secondary">
                  {ASKS}
                </Text>
              </StackItem>
              {send}
              <IconButton label="Close" size="sm" variant="ghost" icon={<Icon icon={X} />} onClick={() => setOpen(false)} />
            </HStack>
          )}
        />
      </VStack>
    </Dialog>
  );
}
