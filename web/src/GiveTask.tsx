// The prompt for a new task (#1496), in Start new's dialog and in an empty Inbox (#1535), and the
// tasks sent from it. A press is one of the Inbox's presses (`answers.ts`): its id, the retry and
// the kept text are theirs.
import {useEffect, useRef, useState, type CSSProperties, type FocusEvent} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Banner} from '@astryxdesign/core/Banner';
import {Button} from '@astryxdesign/core/Button';
import {ChatComposer} from '@astryxdesign/core/Chat';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Heading, Text} from '@astryxdesign/core/Text';
import {pressId} from './answers.ts';
import {age, type Board, type Given} from './board.ts';
import type {Item} from './inbox.ts';
import {NEW_TASK, answers, setCard, taskArrived, useAnswers, useKept} from './inboxStore.ts';
import {Caps, Quiet} from './KeyHint.tsx';
import {sendFromField} from './tabs/Inbox.tsx';

const ASKS = 'What should the fleet do?';
const EXAMPLES = ['Build an iOS app for my recipes', 'Fix the failing tests in my-repo', 'Review the open pull requests'];

/** A bare field: the composer's box around it is what is seen. It grows with the text. */
const FIELD: CSSProperties & {fieldSizing: 'content'} = {
  fieldSizing: 'content',
  width: '100%',
  minHeight: '3lh',
  maxHeight: '12lh',
  padding: 0,
  border: 0,
  outline: 'none',
  resize: 'none',
  background: 'transparent',
  color: 'var(--color-text-primary)',
  font: 'inherit',
  // Larger than the lines around it, and 16 px keeps a phone from zooming in.
  fontSize: 16,
  lineHeight: 1.5,
};

/** The heading in the body's face, large and tight. */
const HEADING: CSSProperties = {fontFamily: 'var(--font-family-body)', fontSize: 28, fontWeight: 600, letterSpacing: '-0.02em', lineHeight: 1.2};

/**
 * One object: corners that match its buttons, a thin quiet line, soft depth (the composer's), and
 * a faint accent ring with the focus.
 */
const box = (isFocused: boolean) =>
  ({
    '--radius-chat': 'var(--radius-page)',
    '--radius-inner': '4px',
    borderRadius: 'var(--radius-page)',
    boxShadow: isFocused
      ? '0 0 0 1px color-mix(in srgb, var(--color-accent) 40%, transparent), 0 0 0 4px color-mix(in srgb, var(--color-accent) 10%, transparent)'
      : '0 0 0 1px var(--color-border)',
    transition: 'box-shadow 150ms ease-out',
  }) as CSSProperties;

const CHIP: CSSProperties = {borderRadius: 'var(--radius-page)', borderColor: 'var(--color-border)', color: 'var(--color-text-secondary)', fontWeight: 400};

/** Comes in over 150 ms, rising a little; at once with reduced motion. */
function appear(node: HTMLElement | null) {
  if (!node || matchMedia('(prefers-reduced-motion: reduce)').matches) return;
  node.animate([{opacity: 0, transform: 'translateY(4px)'}, {opacity: 1, transform: 'none'}], {duration: 150, easing: 'ease-out'});
}

const SAID: Record<Given['state'], string> = {
  sent: 'Sent. Not delivered yet.',
  late: 'Sent, but not delivered yet: that is longer than a doorbell takes. The coordinator may be busy or blocked, or its host is not ringing.',
  delivered: 'Delivered to the coordinator.',
  read: 'Read by the coordinator.',
  dead: 'Not read: the fleet handed it back as a dead letter.',
};

/**
 * Whether the prompt has the focus. It lets go only after the click that took it: a prompt that
 * left between a press and its release would move another answer under the pointer.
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
  const onBlur = (event: FocusEvent<HTMLElement>) => {
    const box = event.currentTarget;
    // After the click: it is dispatched in the same task as its release.
    const letGo = () => void setTimeout(() => setFocused(box.contains(document.activeElement)));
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
  // A phone has no such key (#1504).
  const {isMobile} = useAppShellMobile();
  const field = useRef<HTMLTextAreaElement>(null);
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

  const write = (value: string) => setCard(NEW_TASK, {draft: value});
  // The example, ready to be changed: the cursor at its end, nothing sent.
  const take = (example: string) => {
    write(example);
    requestAnimationFrame(() => {
      field.current?.focus();
      field.current?.setSelectionRange(example.length, example.length);
    });
  };

  return (
    <VStack gap={4} data-give-task="" width="100%">
      {hasField && (
        <VStack gap={4} onFocus={onFocus} onBlur={onBlur} onKeyDown={sendFromField(send)}>
          {/* A dialog says it in its title. */}
          {!isDialog && (
            <Heading level={2} justify="center" style={HEADING}>
              {ASKS}
            </Heading>
          )}
          <ChatComposer
            onSubmit={send}
            density="spacious"
            style={box(isFocused)}
            input={
              <textarea
                ref={field}
                aria-label={ASKS}
                placeholder="Say it in your own words. Name a repository or a machine if it matters."
                rows={3}
                autoFocus={isDialog}
                data-autofocus={isDialog || undefined}
                value={draft}
                readOnly={isSending}
                onChange={event => write(event.target.value)}
                style={FIELD}
              />
            }
            footerActions={
              <Text type="supporting" color="secondary">
                The coordinator splits it up and starts the agents.
              </Text>
            }
            sendActions={
              isMobile ? undefined : (
                <Quiet>
                  <Caps keys="mod+enter" />
                </Quiet>
              )
            }
            sendButton={<Button label="Send" variant={canSend ? 'primary' : 'ghost'} isDisabled={!canSend} onClick={send} />}
          />
          {!draft && (
            <div ref={appear}>
              <HStack gap={2} wrap="wrap" hAlign="center">
                {EXAMPLES.map(example => (
                  <Button key={example} label={example} variant="secondary" size="sm" style={CHIP} onClick={() => take(example)} />
                ))}
              </HStack>
            </div>
          )}
        </VStack>
      )}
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
