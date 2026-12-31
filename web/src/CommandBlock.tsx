// A command the operator is to run (#1641): its machine, the command whole, and Copy. The board
// never runs it, and makes no link or markup of it.
import {useEffect, useRef, useState} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {Icon} from '@astryxdesign/core/Icon';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import {VisuallyHidden} from '@astryxdesign/core/VisuallyHidden';
import {Check, Copy} from 'lucide-react';
import {revealed, type Command} from './inbox.ts';
import {Caps} from './KeyHint.tsx';

/** How long the button says "Copied". */
const SAID_MS = 2000;

/** `label` names what is no command to run, such as a link (#3175). */
export function CommandBlock({of: {machine, command}, hasKey, label = 'Command'}: {of: Command; hasKey?: boolean; label?: string}) {
  const {isMobile} = useAppShellMobile();
  // `selected`: the page has no clipboard, or the browser refused it.
  const [state, setState] = useState<'ready' | 'copied' | 'selected'>('ready');
  const text = useRef<HTMLSpanElement>(null);
  const timer = useRef(0);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  const shown = revealed(command);
  // What reads otherwise than it would run is not offered for copying.
  const isHiding = shown !== command;

  const copy = async () => {
    window.clearTimeout(timer.current);
    try {
      // Missing on a page over plain http from another machine.
      await navigator.clipboard.writeText(command);
      setState('copied');
      timer.current = window.setTimeout(() => setState('ready'), SAID_MS);
    } catch {
      getSelection()?.selectAllChildren(text.current!);
      setState('selected');
    }
  };

  return (
    <Card variant="muted" padding={3} data-command="">
      <VStack gap={2}>
        <HStack gap={2} vAlign="center">
          <StackItem size="fill" style={{minWidth: 0}}>
            <Text type="supporting" color="secondary" display="block" wordBreak="break-word">
              {machine ? (
                <>
                  Run on <Text type="supporting" weight="semibold">{machine}</Text>
                </>
              ) : (
                label
              )}
            </Text>
          </StackItem>
          {hasKey && !isMobile && !isHiding && (
            <Caps keys="y" />
          )}
          {!isHiding && (
            <Button
              label={state === 'copied' ? 'Copied' : 'Copy'}
              size="sm"
              icon={<Icon icon={state === 'copied' ? Check : Copy} size="sm" />}
              // Wide enough for either word, so the row does not move.
              style={{minWidth: 96, ...(isMobile && {minHeight: 44})}}
              onClick={copy}
            />
          )}
        </HStack>
        <Text type="code" display="block">
          {/* In the order of its characters, so no letter of another script turns it round. */}
          <span ref={text} data-command-text="" style={{display: 'block', direction: 'ltr', unicodeBidi: 'bidi-override', whiteSpace: 'pre-wrap', overflowWrap: 'anywhere'}}>
            {shown}
          </span>
        </Text>
        {isHiding && (
          <Text type="supporting" color="secondary" display="block">
            This command holds characters you would not see, written out above as ⟨U+…⟩. It is not offered for copying.
          </Text>
        )}
        {state === 'selected' && (
          <Text type="supporting" color="secondary" display="block">
            Not copied: the browser gives this page no clipboard. The command is selected, copy it yourself.
          </Text>
        )}
        {/* Always on the page, so that what appears in it is read out. */}
        <VisuallyHidden>
          <span role="status">{state === 'copied' ? 'Copied' : state === 'selected' ? 'Not copied: the command is selected.' : ''}</span>
        </VisuallyHidden>
      </VStack>
    </Card>
  );
}
