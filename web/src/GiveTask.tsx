// The prompt for a new task (#1496), in Start new's dialog and in an empty Inbox (#1535), and the
// list of the tasks sent. A press is one of the Inbox's presses (`answers.ts`): its id, the retry and
// the kept text are theirs.
import {useCallback, useEffect, useRef, useState, type FocusEvent, type ReactNode} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Banner} from '@astryxdesign/core/Banner';
import {Button} from '@astryxdesign/core/Button';
import {ChatSendButton} from '@astryxdesign/core/Chat';
import {Icon} from '@astryxdesign/core/Icon';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {List, ListItem} from '@astryxdesign/core/List';
import {Heading, Text} from '@astryxdesign/core/Text';
import {useToast} from '@astryxdesign/core/Toast';
import {pressId} from './answers.ts';
import {Composer, FIELD} from './Attach.tsx';
import {composed, isUploading} from './attach.ts';
import {type Board, type Given} from './board.ts';
import {settling, type Item} from './inbox.ts';
import {NEW_TASK, SETUP, answers, dismissTask, setCard, taskArrived, useAnswers, useKept} from './inboxStore.ts';
import {ArrowRight} from 'lucide-react';
import {ReportEnd} from './ReportEnd.tsx';
import {useKeptInSight, useSeen} from './seen.ts';
import {taskSays} from './started.ts';
import {sendFromField} from './tabs/Inbox.tsx';
import {FLUSH, ofChat, ofGiven, oneList, TaskRow, UNDER_WORDS} from './TaskRow.tsx';

export const SENT = 'Sent to the coordinator. You find it at the bottom of the Inbox.';

/** How many rows of the list show before 'N more'. */
const SHOWN = 3;
const ASKS = 'What should the fleet do?';
const EXAMPLES = ['Build an iOS app for my recipes', 'Fix the failing tests in my-repo', 'Review the open pull requests'];

/** The prompt's field: room for a few lines before it grows. */
const PROMPT_FIELD = {...FIELD, minHeight: '3lh'};

/** In the window the text is larger. */
const WINDOW_FIELD = {...PROMPT_FIELD, fontSize: 18};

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
  const all = useAnswers();
  const mine = all[NEW_TASK];
  // A repository row's presses (#1902) are tasks too: the board settles them the same way.
  useEffect(() => {
    if (!board) return;
    const rows = Object.values(all).filter(a => a.ask.startsWith(SETUP));
    // Listed as sent settles it too: an answered task waits for nothing.
    const isThere = (a: (typeof rows)[number]) =>
      board.given?.sent.some(g => g.press === a.press) || board.given?.repos?.some(r => a.ask === SETUP + r.repo && (r.waits === a.press || r.agent));
    answers.seen(rows.map(a => ({id: a.ask, answer: isThere(a) ? {answer: a.answer} : undefined}) as Item), askedAt);
  }, [board, all, askedAt]);
  useEffect(() => {
    if (!board) return;
    const arrived = mine && board.given?.sent.some(g => g.press === mine.press) ? {answer: mine.answer} : undefined;
    if (arrived) taskArrived(arrived.answer);
    answers.seen([{id: NEW_TASK, answer: arrived} as Item], askedAt);
  }, [board, mine, askedAt]);
}

/**
 * Without `isPrompt`, only what did not go through. A field that has the focus
 * stays, so none is taken from under the person typing.
 */
/** The presses sent as "Start without questions": the other choice is another press. */
const skipped = new Set<string>();

export function GiveTask({
  given,
  isPrompt,
  isDialog,
  isAboveSteps,
  onSent,
  titleRow,
}: {
  given: NonNullable<Board['given']>;
  isPrompt: boolean;
  isDialog?: boolean;
  /** The First steps stand below (#1899): they say how, so no command of the prompt's own. */
  isAboveSteps?: boolean;
  /** The hub took a press made here. */
  onSent?: () => void;
  /** The window's title row, drawn with what belongs in it: a phone's Send. */
  titleRow?: (send: ReactNode) => ReactNode;
}) {
  const {draft = '', files} = useKept().cards[NEW_TASK] ?? {};
  const mine = useAnswers()[NEW_TASK];
  const {isFocused, onFocus, onBlur} = useHeldFocus();
  const text = composed(draft, files);
  const isSending = mine?.phase === 'saving';
  const isUp = given.coordinator !== null;
  const canSend = text !== '' && isUp && !isSending && !isUploading(files);
  const {isMobile} = useAppShellMobile();
  const field = useRef<HTMLTextAreaElement>(null);
  const toast = useToast();
  // The window says it itself, once it has gone.
  const saySent = useCallback(() => void toast({body: SENT}), [toast]);
  const scrolls = useRef<HTMLDivElement>(null);
  const seen = useSeen();
  useKeptInSight(scrolls, isDialog && isMobile ? seen : null);
  const hasField = isPrompt || isFocused;
  const pressed = useRef<string>(undefined);
  const isTaken = (mine?.phase === 'sent' && mine.press === pressed.current) || given.sent.some(g => g.press === pressed.current);
  useEffect(() => {
    if (!pressed.current || !isTaken) return;
    pressed.current = undefined;
    (onSent ?? saySent)();
  }, [isTaken, onSent, saySent]);

  const give = (withoutQuestions: boolean) => {
    if (!canSend) return;
    // The same text and choice after a failure is the same press: the hub may have taken it.
    const press = mine?.phase === 'failed' && mine.answer === text && skipped.has(mine.press) === withoutQuestions ? mine.press : pressId();
    if (withoutQuestions) skipped.add(press);
    pressed.current = press;
    answers.press({ask: NEW_TASK, press, answer: text, approve: false, ...(withoutQuestions && {withoutQuestions})});
  };
  const send = () => give(false);
  const isFailed = mine?.phase === 'failed' && mine.answer === text;
  if (!hasField && !isFailed) return null;

  const write = (value: string) => setCard(NEW_TASK, {draft: value});
  // The example, ready to be changed: the cursor at its end, nothing sent.
  const take = (example: string) => {
    write(example);
    requestAnimationFrame(() => {
      field.current?.focus();
      field.current?.setSelectionRange(example.length, example.length);
    });
  };

  const composer = (
    <Composer
      field={NEW_TASK}
      onSend={send}
      isSendOff={!canSend}
      hasNoSend={isDialog && isMobile}
      density="spacious"
      text={{
        ref: field,
        'aria-label': ASKS,
        placeholder: 'Say it in your own words. Name a repository or a machine if it matters.',
        rows: 3,
        autoFocus: isDialog,
        'data-autofocus': isDialog || undefined,
        readOnly: isSending,
        onChange: event => write(event.target.value),
        // A phone's keyboard leaves little room: the field scrolls sooner there.
        style: isDialog ? {...WINDOW_FIELD, ...(isMobile && {maxHeight: '6lh'})} : PROMPT_FIELD,
      }}
    />
  );
  const helper = (
    <Text type="supporting" color="secondary">
      {given.stages ? 'A goal begins with questions to you.' : 'The coordinator splits it up and starts the agents.'}
    </Text>
  );
  const skip = given.stages && (
    <Button label="Start without questions" variant="secondary" size={isMobile ? 'lg' : 'md'} isDisabled={!canSend} onClick={() => give(true)} style={{width: '100%'}} />
  );
  const examples = !draft && (
    <div ref={appear}>
      {isMobile ? (
        <List hasDividers edge="flush">
          {EXAMPLES.map(example => (
            <ListItem key={example} label={example} onClick={() => take(example)} endContent={<Icon icon={ArrowRight} size="sm" color="secondary" />} />
          ))}
        </List>
      ) : (
        <HStack gap={2} wrap="wrap" hAlign={isDialog ? 'start' : 'center'}>
          {EXAMPLES.map(example => (
            <Button key={example} label={example} variant="secondary" size="sm" onClick={() => take(example)} />
          ))}
        </HStack>
      )}
    </div>
  );
  const notes = (
    <>
      {hasField && !isUp && (
        <Text type="supporting" display="block" wordBreak="break-word">
          {isAboveSteps ? (
            'No coordinator is up. The first steps are below. What you type here is kept.'
          ) : (
            <>
              No coordinator is up. Start one on a connected machine with <Text type="code">agent-fleet coordinator claude</Text>. What you type here is kept.
            </>
          )}
        </Text>
      )}
      {isFailed && <Banner status="error" title={`Not sent: ${mine.error}`} description={`Your text is kept. ${hasField ? 'Send' : 'Start new, then Send,'} tries again.`} />}
    </>
  );

  if (isDialog) {
    return (
      <VStack gap={0} data-give-task="" width="100%" onKeyDown={sendFromField(send)} style={isMobile ? {minHeight: 0} : undefined}>
        {titleRow?.(isMobile ? <ChatSendButton isDisabled={!canSend} onSend={send} style={{minWidth: 44, minHeight: 44}} /> : null)}
        <VStack ref={scrolls} gap={3} style={{padding: '8px 20px 16px', ...(isMobile && {minHeight: 0, overflowY: 'auto'})}}>
          {composer}
          {skip}
          {examples}
          {notes}
        </VStack>
        <div style={{padding: '12px 20px', borderTop: '1px solid var(--color-border)', flexShrink: 0}}>{helper}</div>
      </VStack>
    );
  }
  return (
    <VStack gap={4} data-give-task="" width="100%">
      {hasField && (
        <VStack gap={4} onFocus={onFocus} onBlur={onBlur} onKeyDown={sendFromField(send)}>
          <Heading level={2} justify="center">
            {ASKS}
          </Heading>
          {composer}
          {skip}
          {helper}
          {examples}
        </VStack>
      )}
      {notes}
    </VStack>
  );
}

/** The tasks handed in, from the board and from chats, last on the Inbox. */
export function SentTasks({given, token, skew, hasHosts, under}: {given: NonNullable<Board['given']>; token: string; skew: number; hasHosts: boolean; /** What more stands under a sent text. */ under?: (given: Given) => ReactNode}) {
  const mine = useAnswers()[NEW_TASK];
  // Cleared here: the line goes at the press. A reason: the hub did not take it, and it is back.
  const [cleared, setCleared] = useState<Readonly<Record<string, string | null>>>({});
  // One list, however the work came in.
  const listed = oneList([...given.sent, ...(given.older ?? [])].map(ofGiven), (given.chats?.tasks ?? []).map(ofChat)).filter(line => cleared[line.id] !== null);
  const [isAll, setAll] = useState(false);
  const hidden = listed.slice(SHOWN);
  const failed = hidden.filter(line => line.says.word === 'Failed').length;
  const clearedAt = useRef(0);
  const clear = (id: string, button: HTMLElement, isKeys: boolean) => {
    // The next line comes up under the pointer: the second click of a double one must not clear it.
    if (settling(Date.now(), clearedAt.current, false)) return;
    clearedAt.current = Date.now();
    // The focus would fall to the page with the line.
    const line = button.closest('[data-given]');
    const near = [line?.nextElementSibling, line?.previousElementSibling].map(l => l?.querySelector<HTMLElement>('[data-clear]'));
    if (isKeys) near.find(Boolean)?.focus();
    setCleared(was => ({...was, [id]: null}));
    dismissTask(id).catch((error: Error) => setCleared(was => ({...was, [id]: error.message})));
  };
  // Until the board lists it, which can be before the hub's reply to the press is here.
  const isListed = given.sent.some(g => g.press === mine?.press);
  const onItsWay = isListed ? null : mine?.phase === 'saving' ? 'Sending…' : mine?.phase === 'sent' ? 'Sent' : null;
  if (onItsWay === null && !listed.length) return null;
  return (
    <VStack gap={2} width="100%" aria-live="polite">
      <Heading level={5} accessibilityLevel={2} color="secondary">Sent to the coordinator</Heading>
      {onItsWay && <TaskRow line={{id: NEW_TASK, state: 'sent', says: taskSays({state: 'sent'}), text: mine!.answer, from: [], said: onItsWay, agents: []}} skew={skew} hasHosts={hasHosts} />}
      {listed.slice(0, isAll ? undefined : SHOWN).map(line => (
        <TaskRow
          key={line.id}
          line={{...line, note: cleared[line.id] ? `Not cleared: ${cleared[line.id]}` : !line.report && (line.state === 'late' || line.state === 'dead') ? SAID[line.state] : undefined}}
          skew={skew}
          hasHosts={hasHosts}
          onClear={(button, isKeys) => clear(line.id, button, isKeys)}
          end={<ReportEnd given={line.id} card={line.card} says={given.says} token={token} skew={skew} />}
          under={line.given && under?.(line.given)}
        />
      ))}
      {hidden.length > 0 && (
        <HStack style={{paddingInlineStart: UNDER_WORDS}}>
          <Button label={isAll ? 'Show fewer' : `${hidden.length} more${failed ? `, ${failed} failed` : ''}`} size="sm" variant="ghost" style={FLUSH} onClick={() => setAll(!isAll)} />
        </HStack>
      )}
    </VStack>
  );
}
