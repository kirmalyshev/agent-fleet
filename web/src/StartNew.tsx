// Start new (#1535): the button on every tab's title line, and the window it opens.
import {createContext, useContext, useEffect, useState} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Dialog} from '@astryxdesign/core/Dialog';
import {Icon} from '@astryxdesign/core/Icon';
import {IconButton} from '@astryxdesign/core/IconButton';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import {useToast} from '@astryxdesign/core/Toast';
import {Plus, X} from 'lucide-react';
import type {Board} from './board.ts';
import {GiveTask} from './GiveTask.tsx';
import {Caps} from './KeyHint.tsx';
import {keyFor} from './keys.ts';
import {PANEL, useEntrance} from './overlay.ts';

const ASKS = 'What should the fleet do?';

let opener: (() => void) | undefined;
/** Start new, for a click or a key press; nothing before the board is there. */
export const openStartNew = () => opener?.();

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
  useEffect(() => {
    // Where the page is the prompt, its field: a window over it would be a second one.
    opener = () => (isPromptPage ? document.querySelector<HTMLTextAreaElement>('[data-give-task] textarea')?.focus() : setOpen(true));
    return () => void (opener = undefined);
  }, [isPromptPage]);
  // The window does not list what was sent: it goes, and says where the task went.
  const onSent = () => {
    setOpen(false);
    toast({body: 'Sent to the coordinator. The Inbox follows it.'});
  };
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
      position={isMobile ? {top: 8, start: 16} : {top: '18vh', start: 'max(16px, calc(50vw - 360px))'}}
      style={PANEL}>
      <VStack gap={0}>
        <HStack hAlign="between" vAlign="center" style={{padding: '12px 12px 0 20px'}}>
          <Text type="supporting" color="secondary">
            {ASKS}
          </Text>
          <IconButton label="Close" size="sm" variant="ghost" icon={<Icon icon={X} />} onClick={() => setOpen(false)} />
        </HStack>
        <GiveTask given={given} skew={skew} isPrompt isDialog onSent={onSent} />
      </VStack>
    </Dialog>
  );
}
