// Start new (#1535): the button on every tab, and the prompt it opens.
import {useEffect, useState} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Dialog, DialogHeader} from '@astryxdesign/core/Dialog';
import {Icon} from '@astryxdesign/core/Icon';
import {Layout, LayoutContent} from '@astryxdesign/core/Layout';
import {Plus} from 'lucide-react';
import type {Board} from './board.ts';
import {GiveTask} from './GiveTask.tsx';

let opener: (() => void) | undefined;
/** Opens Start new's window, for a key press; nothing before the board is there. */
export const openStartNew = () => opener?.();

/** `isHidden`: the page is the prompt already. A dialog that is open stays. */
export function StartNew({given, skew, isHidden}: {given: NonNullable<Board['given']>; skew: number; isHidden: boolean}) {
  const {isMobile} = useAppShellMobile();
  const [isOpen, setOpen] = useState(false);
  useEffect(() => {
    opener = () => setOpen(true);
    return () => void (opener = undefined);
  }, []);
  return (
    <>
      {!isHidden && <Button label="Start new" variant="primary" icon={<Icon icon={Plus} />} onClick={() => setOpen(true)} />}
      {isOpen && (
        // A phone's keyboard covers the lower half: the dialog stands at the top, Send in reach.
        <Dialog isOpen purpose="form" onOpenChange={setOpen} width={720} position={isMobile ? {top: 8} : undefined}>
          <Layout
            header={<DialogHeader title="What should the fleet do?" onOpenChange={setOpen} />}
            content={
              <LayoutContent>
                <GiveTask given={given} skew={skew} isPrompt isDialog />
              </LayoutContent>
            }
          />
        </Dialog>
      )}
    </>
  );
}
