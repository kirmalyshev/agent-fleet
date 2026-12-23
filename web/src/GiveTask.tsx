// The task field at the top of the Inbox (#1496). A press is one of the Inbox's presses
// (`answers.ts`): its id, the retry and the kept text are theirs.
import {useEffect, useRef, useState, type FocusEvent} from 'react';
import {Banner} from '@astryxdesign/core/Banner';
import {Button} from '@astryxdesign/core/Button';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import {TextArea} from '@astryxdesign/core/TextArea';
import {pressId} from './answers.ts';
import {age, type Board, type Given} from './board.ts';
import {NEW_TASK, answers, setCard, useAnswers, useKept} from './inboxStore.ts';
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

export function GiveTask({given, skew}: {given: NonNullable<Board['given']>; skew: number}) {
  const draft = useKept().cards[NEW_TASK]?.draft ?? '';
  const mine = useAnswers()[NEW_TASK];
  const {isFocused, onFocus, onBlur} = useHeldFocus();
  const text = draft.trim();
  const isSending = mine?.phase === 'saving';
  const isUp = given.coordinator !== null;
  const canSend = text !== '' && isUp && !isSending;
  const sendKey = useSendKey();

  const send = () => {
    if (!canSend) return;
    // The same text after a failure is the same press: the hub may have taken it.
    const press = mine?.phase === 'failed' && mine.answer === text ? mine.press : pressId();
    answers.press({ask: NEW_TASK, press, answer: text, approve: false});
  };
  // Until the board lists it.
  const onItsWay = isSending ? 'Sending…' : mine?.phase === 'sent' && !given.sent.some(g => g.press === mine.press) ? SAID.sent : null;

  return (
    <VStack gap={2} data-give-task="">
      <HStack gap={2} vAlign="end">
        <StackItem size="fill" style={{minWidth: 0}} onKeyDown={sendFromField(send)}>
          <TextArea
            label="What should the fleet do?"
            rows={isFocused || draft ? 4 : 1}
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
      </HStack>
      {!isUp && (
        <Text type="supporting" display="block" wordBreak="break-word">
          No coordinator is up. Start one on a connected machine with <Text type="code">agent-fleet coordinator claude</Text>. What you type here is kept.
        </Text>
      )}
      {mine?.phase === 'failed' && mine.answer === text && <Banner status="error" title={`Not sent: ${mine.error}`} description="Your text is kept. Send tries again." />}
      {(onItsWay || given.sent.length > 0) && (
        <VStack gap={1} aria-live="polite">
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
