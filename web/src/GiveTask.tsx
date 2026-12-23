// The prompt for a new task (#1496), in Start new's dialog and in an empty Inbox (#1535), and the
// tasks sent from it. A press is one of the Inbox's presses (`answers.ts`): its id, the retry and
// the kept text are theirs.
import {useEffect, useRef, useState, type FocusEvent} from 'react';
import {Banner} from '@astryxdesign/core/Banner';
import {Button} from '@astryxdesign/core/Button';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Heading, Text} from '@astryxdesign/core/Text';
import {TextArea} from '@astryxdesign/core/TextArea';
import {pressId} from './answers.ts';
import {age, type Board, type Given} from './board.ts';
import type {Item} from './inbox.ts';
import {NEW_TASK, answers, setCard, taskArrived, useAnswers, useKept} from './inboxStore.ts';
import {useSendKey} from './SendKey.tsx';
import {sendFromField} from './tabs/Inbox.tsx';

const SAID: Record<Given['state'], string> = {
  sent: 'Sent. Not delivered yet.',
  late: 'Sent, but not delivered yet: that is longer than a doorbell takes. The coordinator may be busy or blocked, or its host is not ringing.',
  delivered: 'Delivered to the coordinator.',
  read: 'Read by the coordinator.',
  dead: 'Not read: the fleet handed it back as a dead letter.',
};

/**
 * Whether the field has the focus. It lets go only after the click that took it: a field that
 * shrank between a press and its release would move another answer under the pointer.
 */
function useHeldFocus() {
  const [isFocused, setFocused] = useState(false);
  const isDown = useRef(false);
  useEffect(() => {
    const down = () => (isDown.current = true);
    const up = () => (isDown.current = false);
    const events = [['pointerdown', down], ['pointerup', up], ['pointercancel', up]] as const;
    events.forEach(([name, on]) => addEventListener(name, on, true));
    return () => events.forEach(([name, on]) => removeEventListener(name, on, true));
  }, []);
  const onBlur = (event: FocusEvent<HTMLTextAreaElement>) => {
    const field = event.target;
    // After the click: it is dispatched in the same task as its release.
    const letGo = () => void setTimeout(() => setFocused(document.activeElement === field));
    // A touch blurs after its release, a mouse before it.
    if (isDown.current) addEventListener('pointerup', letGo, {once: true});
    else letGo();
  };
  return {isFocused, onFocus: () => setFocused(true), onBlur};
}

/**
 * What the hub's board says settles the task's press, on whichever tab it was sent from: a task
 * whose reply was lost is on the board all the same.
 */
export function useTaskTruth(board: Board | null, askedAt: number) {
  const mine = useAnswers()[NEW_TASK];
  useEffect(() => {
    if (!board) return;
    const arrived = mine && board.given?.sent.some(g => g.press === mine.press) ? {answer: mine.answer} : undefined;
    if (arrived) taskArrived(arrived.answer);
    answers.seen([{id: NEW_TASK, answer: arrived} as Item], askedAt);
  }, [board, mine, askedAt]);
}

/**
 * Without `isPrompt`, only what was sent and what did not go through. A field that has the focus
 * stays, so none is taken from under the person typing.
 */
export function GiveTask({given, skew, isPrompt, isDialog}: {given: NonNullable<Board['given']>; skew: number; isPrompt: boolean; isDialog?: boolean}) {
  const draft = useKept().cards[NEW_TASK]?.draft ?? '';
  const mine = useAnswers()[NEW_TASK];
  const {isFocused, onFocus, onBlur} = useHeldFocus();
  const text = draft.trim();
  const isSending = mine?.phase === 'saving';
  const isUp = given.coordinator !== null;
  const canSend = text !== '' && isUp && !isSending;
  const sendKey = useSendKey();
  const hasField = isPrompt || isFocused;

  const send = () => {
    if (!canSend) return;
    // The same text after a failure is the same press: the hub may have taken it.
    const press = mine?.phase === 'failed' && mine.answer === text ? mine.press : pressId();
    answers.press({ask: NEW_TASK, press, answer: text, approve: false});
  };
  // Until the board lists it.
  const onItsWay = isSending ? 'Sending…' : mine?.phase === 'sent' && !given.sent.some(g => g.press === mine.press) ? SAID.sent : null;

  const isFailed = mine?.phase === 'failed' && mine.answer === text;
  if (!hasField && !isFailed && !onItsWay && given.sent.length === 0) return null;

  return (
    <VStack gap={2} data-give-task="">
      {hasField && <HStack gap={2} vAlign="end">
        <StackItem size="fill" style={{minWidth: 0}} onKeyDown={sendFromField(send)}>
          <TextArea
            label="What should the fleet do?"
            rows={isDialog || isFocused || draft ? 4 : 1}
            hasAutoFocus={isDialog}
            width="100%"
            value={draft}
            isReadOnly={isSending}
            onFocus={onFocus}
            onBlur={onBlur}
            onChange={value => setCard(NEW_TASK, {draft: value})}
          />
        </StackItem>
        <StackItem style={{flexShrink: 0}}>
          <Button label="Send" variant="primary" endContent={sendKey} isDisabled={!canSend} onClick={send} />
        </StackItem>
      </HStack>}
      {hasField && !isUp && (
        <Text type="supporting" display="block" wordBreak="break-word">
          No coordinator is up. Start one on a connected machine with <Text type="code">agent-fleet coordinator claude</Text>. What you type here is kept.
        </Text>
      )}
      {isFailed && <Banner status="error" title={`Not sent: ${mine.error}`} description={`Your text is kept. ${hasField ? 'Send' : 'Start new, then Send,'} tries again.`} />}
      {(onItsWay || given.sent.length > 0) && (
        <VStack gap={1} aria-live="polite">
          {/* Without the field above, the lines say what they are. */}
          {!hasField && <Heading level={5} accessibilityLevel={2} color="secondary">Sent to the coordinator</Heading>}
          {onItsWay && <Text type="supporting" color="secondary" display="block">{onItsWay}</Text>}
          {given.sent.map(g => (
            <VStack key={g.id} gap={0} data-given={g.state}>
              <Text type="supporting" display="block" maxLines={1} hasTruncateTooltip={false}>{g.text}</Text>
              <Text type="supporting" color="secondary" display="block" wordBreak="break-word">
                {`${SAID[g.state]} · ${age(Date.now() + skew - Date.parse(g.since))} ago`}
              </Text>
            </VStack>
          ))}
        </VStack>
      )}
    </VStack>
  );
}
