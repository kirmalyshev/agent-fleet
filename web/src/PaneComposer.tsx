// The composer of one pane (#1465): a message written beside the terminal and sent whole, as one
// paste and then Enter. The draft stays until the hub says it was typed.
import {useEffect, useRef, useState} from 'react';
import {Button} from '@astryxdesign/core/Button';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import {Composer, FIELD} from './Attach.tsx';
import {isUploading} from './attach.ts';
import {recalled, remembered, sends} from './composing.ts';
import {UNCONFIRMED, cardOf, detachFile, paneField, setCard, useKept} from './inboxStore.ts';
import type {Outcome} from './paneSocket.ts';
import {pasted, typed, type Input} from './panes.ts';

/** The keys of a prompt's menu. */
const MENU_KEYS: [name: string, input: Input][] = [
  ['1', typed('1')],
  ['2', typed('2')],
  ['3', typed('3')],
  ['↑', typed('\x1b[A')],
  ['↓', typed('\x1b[B')],
  ['Enter', typed('\r')],
  ['Esc', typed('\x1b')],
];

type Props = {
  agent: string;
  isPhone: boolean;
  /** A touch screen has the menu's keys in the pane's key row. */
  isTouch: boolean;
  isLive: boolean;
  /** As the page last read it, some seconds old: the hub asks its own at the send. */
  isBlocked: boolean;
  /** When that was asked for. */
  stateAt: number;
  /** A pane of another computer: its path would be a file of the hub's machine. */
  hasNoFiles?: boolean;
  /** `false`: the pane is not live, and nothing was sent. */
  send: (input: Input, settle?: (outcome: Outcome) => void) => boolean;
};

export function PaneComposer({agent, isPhone, isTouch, isLive, isBlocked, stateAt, hasNoFiles = false, send}: Props) {
  const field = paneField(agent);
  const card = useKept().cards[field] ?? {};
  const isSending = card.send?.at === 'sending';
  const failed = card.send?.at === 'failed' ? card.send : null;
  const atPrompt = isBlocked || !!failed?.isBlocked;
  const hasMessage = !!card.draft?.trim() || (!hasNoFiles && !!card.files?.length);
  // The agent went on: a state read since the refusal says so, and the draft stays.
  const isLifted = !!failed?.isBlocked && !isBlocked && stateAt > (failed.since ?? 0);
  useEffect(() => {
    if (isLifted) setCard(field, {send: undefined});
  }, [isLifted, field]);
  /** Where ↑ has got to in what was sent. */
  const at = useRef<number | null>(null);

  const settle = (text: string, files: string[]) => (outcome: Outcome) => {
    if (outcome.how !== 'typed') {
      const why = outcome.how === 'refused' ? outcome.why : UNCONFIRMED;
      return setCard(field, {send: {at: 'failed', why, isBlocked: outcome.how === 'refused' && outcome.isBlocked, since: Date.now()}});
    }
    const now = cardOf(field);
    if (text) setCard(field, {sent: remembered(now.sent, text)});
    // What was typed or attached since is the next message's.
    if ((now.draft ?? '').trim() === text) setCard(field, {draft: ''});
    now.files?.filter(file => file.file && files.includes(file.file)).forEach(file => detachFile(field, file.key));
    setCard(field, {send: undefined});
  };

  const deliver = (anyway: boolean) => {
    const {draft = '', files = [], send: now} = cardOf(field);
    const text = draft.trim();
    const done = hasNoFiles ? [] : files.flatMap(file => (file.phase === 'done' && file.file ? [file.file] : []));
    if (now?.at === 'sending' || (!hasNoFiles && isUploading(files)) || (!text && !done.length)) return;
    if (isBlocked && !anyway) return setCard(field, {send: {at: 'failed', why: 'the agent waits at a prompt', isBlocked: true, since: Date.now()}});
    at.current = null;
    setCard(field, {send: {at: 'sending'}});
    if (!send({type: 'send', text, files: done, ...(anyway && {anyway})}, settle(text, done))) setCard(field, {send: {at: 'failed', why: 'the pane is not connected'}});
  };

  return (
    <VStack gap={1} data-composer="" style={{paddingBlockEnd: 'var(--spacing-2)'}}>
      {failed && !failed.isBlocked && (
        <Text type="supporting" role="status">
          {failed.why === UNCONFIRMED ? `Not confirmed as sent: ${failed.why}.` : `Not sent: ${failed.why}.`}
        </Text>
      )}
      {atPrompt && (
        <HStack gap={1} vAlign="center" wrap="wrap" role="status" data-at-prompt="">
          <Text type="supporting">{hasMessage ? 'The agent waits at a prompt, so your message is not sent.' : 'The agent waits at a prompt.'}</Text>
          {!isTouch && MENU_KEYS.map(([name, input]) => <Button key={name} size="sm" label={name} isDisabled={!isLive} onClick={() => void send(input)} />)}
          {hasMessage && <Button size="sm" variant="ghost" label="Send text anyway" isDisabled={!isLive || isSending} onClick={() => deliver(true)} />}
        </HStack>
      )}
      <Composer
        field={field}
        hasNoFiles={hasNoFiles}
        onSend={() => deliver(false)}
        isSendOff={!isLive || isSending}
        text={{
          'aria-label': 'Message to the agent',
          placeholder: isPhone ? 'Message the agent' : 'Message the agent. Enter sends, Shift+Enter is a new line.',
          rows: 1,
          style: {...FIELD, maxHeight: '8lh'},
          // What is on its way stays as it was sent, unless it is rewritten.
          onChange: event => setCard(field, {draft: event.target.value, ...(!isSending && {send: undefined})}),
          onKeyDown: event => {
            const {key, shiftKey, altKey, ctrlKey, metaKey, currentTarget} = event;
            if (sends({key, shiftKey, altKey, keyCode: event.keyCode, isComposing: event.nativeEvent.isComposing}, isPhone)) {
              event.preventDefault();
              return deliver(false);
            }
            if ((key !== 'ArrowUp' && key !== 'ArrowDown') || shiftKey || altKey || ctrlKey || metaKey) return;
            // Only from the first line up, and the last line down.
            const {value, selectionStart} = currentTarget;
            if ((key === 'ArrowUp' ? value.slice(0, selectionStart) : value.slice(selectionStart)).includes('\n')) return;
            const next = recalled(cardOf(field).sent ?? [], value, at.current, key === 'ArrowUp' ? -1 : 1);
            if (!next) return;
            event.preventDefault();
            at.current = next.at;
            setCard(field, {draft: next.draft});
          },
        }}
      />
    </VStack>
  );
}

/**
 * What was left unsent in a field this page no longer shows (#2093): pasted into the terminal, with
 * no Enter, or thrown away. Each part goes once the hub says it was typed.
 */
export function KeptMessage({agent, isLive, hasNoFiles, send}: Pick<Props, 'agent' | 'isLive' | 'hasNoFiles' | 'send'>) {
  const field = paneField(agent);
  const {draft = '', files = []} = useKept().cards[field] ?? {};
  const [refused, setRefused] = useState<string | null>(null);
  // Parts on their way: nothing is pressed again before the last is answered.
  const [onTheWay, setOnTheWay] = useState(0);
  const isSending = onTheWay > 0;
  const text = draft.trim();
  const done = hasNoFiles ? [] : files.filter(file => file.phase === 'done' && file.file);
  if (!text && !done.length) return null;

  const discard = () => {
    setCard(field, {draft: '', send: undefined});
    if (!hasNoFiles) files.forEach(file => detachFile(field, file.key));
  };
  const paste = () => {
    setRefused(null);
    const parts: [Input, () => void][] = [
      ...(text ? [[pasted(text), () => setCard(field, {draft: '', send: undefined})] as [Input, () => void]] : []),
      ...done.map((file): [Input, () => void] => [{type: 'file', file: file.file!}, () => detachFile(field, file.key)]),
    ];
    for (const [input, gone] of parts) {
      const isOnItsWay = send(input, outcome => {
        setOnTheWay(n => n - 1);
        if (outcome.how === 'typed') return gone();
        setRefused(outcome.how === 'refused' ? outcome.why : UNCONFIRMED);
      });
      if (!isOnItsWay) return;
      setOnTheWay(n => n + 1);
    }
  };
  const said = [text && `“${text}”`, done.length && `${done.length} ${done.length > 1 ? 'files' : 'file'}`].filter(Boolean).join(' and ');

  return (
    <HStack gap={2} vAlign="center" data-kept="" role="status">
      <StackItem size="fill" style={{minWidth: 0}}>
        <Text type="supporting" maxLines={1} hasTruncateTooltip="below">
          {refused ? `Not pasted: ${refused}.` : `Not sent from the message field: ${said}`}
        </Text>
      </StackItem>
      <Button size="sm" label="Paste" isDisabled={!isLive || isSending} style={{flexShrink: 0}} onClick={paste} />
      <Button size="sm" variant="ghost" label="Discard" isDisabled={isSending} style={{flexShrink: 0}} onClick={discard} />
    </HStack>
  );
}
