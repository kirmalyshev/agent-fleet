// Start new (#1535): the button on every tab, and the prompt it opens.
import {useState} from 'react';
import {Button} from '@astryxdesign/core/Button';
import {Dialog, DialogHeader} from '@astryxdesign/core/Dialog';
import {Icon} from '@astryxdesign/core/Icon';
import {Layout, LayoutContent} from '@astryxdesign/core/Layout';
import {Plus} from 'lucide-react';
import type {Board} from './board.ts';
import {GiveTask} from './GiveTask.tsx';

export function StartNew({given, skew}: {given: NonNullable<Board['given']>; skew: number}) {
  const [isOpen, setOpen] = useState(false);
  return (
    <>
      <Button label="Start new" variant="primary" icon={<Icon icon={Plus} />} onClick={() => setOpen(true)} />
      {isOpen && (
        <Dialog isOpen purpose="form" onOpenChange={setOpen} width={560}>
          <Layout
            header={<DialogHeader title="Start new" onOpenChange={setOpen} />}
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
