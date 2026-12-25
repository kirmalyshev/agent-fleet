// A repository row's offer to have its cleanup scripts written (#1902): asked once, then one task
// to the coordinator. What became of it is read from the hub's board, not from this browser.
import {useEffect, useRef, type KeyboardEvent, type MouseEvent} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Banner} from '@astryxdesign/core/Banner';
import {Button} from '@astryxdesign/core/Button';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {Text} from '@astryxdesign/core/Text';
import {pressId} from './answers.ts';
import type {Board} from './board.ts';
import {cleanupState, cleanupTask} from './cleanup.ts';
import {answers, setFilter, setOpen, useAnswers, useKept} from './inboxStore.ts';

/** This question's place among the presses; `Start new`'s text stays its own. */
export const SETUP = 'setup:';

/** One press id a question, kept for Try again, so the hub takes it once. */
const presses = new Map<string, {press: string; openedAt: number}>();

/** A finger's target on a phone. */
const TOUCH = {minHeight: 44};

export function SetupCleanup({host, path, given}: {host: string; path: string; given: Board['given']}) {
  const ask = `${SETUP}${host}:${path}`;
  const mine = useAnswers()[ask];
  const isOpen = useKept().open[ask] ?? false;
  const {isMobile} = useAppShellMobile();
  const box = useRef<HTMLDivElement>(null);
  const isAsking = isOpen || mine?.phase === 'saving' || mine?.phase === 'failed';
  // To Cancel, never to Start it: a second Enter must not send.
  useEffect(() => {
    if (isOpen) box.current?.querySelector<HTMLButtonElement>('[data-cancel] button, button[data-cancel]')?.focus();
  }, [isOpen]);
  // An older hub gives no tasks to read, and takes none.
  if (!given) return null;
  const said = cleanupState(given.sent, host, path);
  const size = isMobile ? TOUCH : undefined;
  const isUp = given.coordinator !== null;

  const open = () => {
    presses.set(ask, {press: pressId(), openedAt: Date.now()});
    setOpen(ask, true);
  };
  const cancel = () => {
    presses.delete(ask);
    answers.discard(ask);
    setOpen(ask, false);
  };
  const start = (event: MouseEvent) => {
    const asked = presses.get(ask);
    // The second click of a double one lands where the first button was.
    if (event.detail > 1 || !asked || Date.now() - asked.openedAt < 400) return;
    setOpen(ask, false);
    answers.press({ask, press: asked.press, answer: cleanupTask(host, path), approve: false});
  };
  // The row under these buttons does not open or close by them, and a held Enter presses once.
  const own = {
    onClick: (event: MouseEvent) => event.stopPropagation(),
    onKeyDown: (event: KeyboardEvent) => {
      event.stopPropagation();
      if (event.repeat && (event.key === 'Enter' || event.key === ' ')) event.preventDefault();
    },
  };

  const body = () => {
    if (said.at === 'agent') {
      const name = said.agent.id.split('/').pop()!;
      return (
        <Text type="supporting" color="secondary" wordBreak="break-word">
          Cleanup scripts: {said.agent.state ? <Link href="#tree" type="supporting" onClick={() => setFilter(name)}>{name}</Link> : name}
        </Text>
      );
    }
    if (said.at === 'coordinator' || mine?.phase === 'sent') {
      return <Text type="supporting" color="secondary">Cleanup scripts: with the coordinator</Text>;
    }
    if (!isAsking) {
      return (
        <HStack gap={2} vAlign="center" wrap="wrap">
          <Button label="Set up cleanup…" variant="ghost" size="sm" style={size} isDisabled={!isUp} onClick={open} />
          {!isUp && <Text type="supporting" color="secondary">No coordinator is up</Text>}
        </HStack>
      );
    }
    const isSending = mine?.phase === 'saving';
    const isFailed = mine?.phase === 'failed';
    return (
      <VStack gap={2} aria-live="polite">
        <Text display="block" wordBreak="break-word">
          The coordinator starts one of your agents. It reads this repository and, where something is missing, opens a draft pull request with the scripts. Nothing is merged.
        </Text>
        {isFailed && <Banner status="error" title={`Not sent: ${mine.error}`} />}
        {!isUp && <Text type="supporting" color="secondary">No coordinator is up</Text>}
        <HStack gap={2} wrap="wrap">
          <Button
            label={isSending ? 'Sending…' : isFailed ? 'Try again' : 'Start it'}
            variant="primary"
            size="sm"
            style={size}
            isDisabled={isSending || !isUp}
            onClick={isFailed ? () => answers.press(mine) : start}
          />
          <Button data-cancel="" label="Cancel" variant="secondary" size="sm" style={size} isDisabled={isSending} onClick={cancel} />
        </HStack>
      </VStack>
    );
  };
  return (
    <div ref={box} data-setup={ask} style={isMobile || isAsking ? {flexBasis: '100%'} : {marginInlineStart: 'auto'}} {...own}>
      {body()}
    </div>
  );
}
