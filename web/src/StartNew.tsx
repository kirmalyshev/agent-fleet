// Start new (#1535): the button on every tab, and the prompt it opens.
import {useEffect, useState, type CSSProperties} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Dialog, DialogHeader} from '@astryxdesign/core/Dialog';
import {Icon} from '@astryxdesign/core/Icon';
import {Layout, LayoutContent} from '@astryxdesign/core/Layout';
import {Plus} from 'lucide-react';
import type {Board} from './board.ts';
import {GiveTask} from './GiveTask.tsx';
import {Hinted} from './KeyHint.tsx';
import {keyFor} from './keys.ts';

/** The title in the body's face, as the heading over the prompt in an empty Inbox is. */
const TITLE_FACE = {'--font-family-heading': 'var(--font-family-body)', textWrap: 'balance'} as CSSProperties;

let opener: (() => void) | undefined;
/** Start new, for a key press; nothing before the board is there. */
export const openStartNew = () => opener?.();

/** `isHidden`: the page is the prompt already. A dialog that is open stays. */
export function StartNew({given, skew, isHidden}: {given: NonNullable<Board['given']>; skew: number; isHidden: boolean}) {
  const {isMobile} = useAppShellMobile();
  const [isOpen, setOpen] = useState(false);
  useEffect(() => {
    // Where the page is the prompt, its field: a window over it would be a second one.
    opener = () => (isHidden ? document.querySelector<HTMLTextAreaElement>('[data-give-task] textarea')?.focus() : setOpen(true));
    return () => void (opener = undefined);
  }, [isHidden]);
  return (
    <>
      {!isHidden && (
        <Hinted label="Start new" of={keyFor('start')}>
          <Button label="Start new" variant="primary" icon={<Icon icon={Plus} />} onClick={() => setOpen(true)} />
        </Hinted>
      )}
      {isOpen && (
        // A phone's keyboard covers the lower half: the dialog stands at the top, Send in reach.
        <Dialog isOpen purpose="form" onOpenChange={setOpen} width={720} position={isMobile ? {top: 8, start: 16} : undefined} style={TITLE_FACE}>
          <Layout
            header={<DialogHeader title="What should the fleet do?" onOpenChange={setOpen} />}
            content={
              <LayoutContent>
                {/* Room for the box's ring, which the scrolling content would cut off. */}
                <div style={{padding: 4}}>
                  <GiveTask given={given} skew={skew} isPrompt isDialog />
                </div>
              </LayoutContent>
            }
          />
        </Dialog>
      )}
    </>
  );
}
