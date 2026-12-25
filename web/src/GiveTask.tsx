// The prompt for a new task (#1496), in Start new's dialog and in an empty Inbox (#1535), and the
// tasks sent from it. A press is one of the Inbox's presses (`answers.ts`): its id, the retry and
// the kept text are theirs.
import {useEffect, useRef, useState, type CSSProperties, type FocusEvent, type ReactNode} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Banner} from '@astryxdesign/core/Banner';
import {Button} from '@astryxdesign/core/Button';
import {ChatSendButton} from '@astryxdesign/core/Chat';
import {Icon} from '@astryxdesign/core/Icon';
import {IconButton} from '@astryxdesign/core/IconButton';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {List, ListItem} from '@astryxdesign/core/List';
import {StatusDot} from '@astryxdesign/core/StatusDot';
import {Heading, Text} from '@astryxdesign/core/Text';
import {pressId} from './answers.ts';
import {Composer, FIELD, ROUND_SEND, SentFiles} from './Attach.tsx';
import {composed, isUploading, plain} from './attach.ts';
import {age, type Board, type Given, type Started} from './board.ts';
import {settling, type Item} from './inbox.ts';
import {NEW_TASK, SETUP, answers, dismissTask, setCard, setFilter, taskArrived, useAnswers, useKept} from './inboxStore.ts';
import {ArrowRight, X} from 'lucide-react';
import {useKeptInSight, useSeen} from './seen.ts';
import {agentSays, startedTree, taskSays, type Says} from './started.ts';
import {sendFromField} from './tabs/Inbox.tsx';

const ASKS = 'What should the fleet do?';
const EXAMPLES = ['Build an iOS app for my recipes', 'Fix the failing tests in my-repo', 'Review the open pull requests'];

/** The prompt's field: room for a few lines before it grows. */
const PROMPT_FIELD = {...FIELD, minHeight: '3lh'};

/** In the window the text is larger. */
const WINDOW_FIELD = {...PROMPT_FIELD, fontSize: 18};

/** The heading in the body's face, large and tight. */
const HEADING: CSSProperties = {fontFamily: 'var(--font-family-body)', fontSize: 28, fontWeight: 600, letterSpacing: '-0.02em', lineHeight: 1.2};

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

const dot = ({word, hue}: Says) => <StatusDot variant="neutral" label={word} style={{backgroundColor: `var(--color-icon-${hue})`, flexShrink: 0}} />;

/** One agent of a task: a mark, its name, its machine and its state. */
function AgentRow({agent, depth}: {agent: Started; depth: number}) {
  const says = agentSays(agent);
  const name = agent.id.split('/').pop()!;
  return (
    <HStack gap={2} vAlign="center" data-started={agent.id} style={{paddingInlineStart: 16 + depth * 16}}>
      {dot(says)}
      <StackItem size="fill" style={{minWidth: 0}}>
        <Text type="supporting" display="block" maxLines={1} hasTruncateTooltip={false}>
          {/* One that is not up is not on the Tree. */}
          {agent.state ? (
            <Link href="#tree" type="supporting" onClick={() => setFilter(name)}>
              {name}
            </Link>
          ) : (
            name
          )}
        </Text>
      </StackItem>
      <Text type="supporting" color="secondary">
        {[agent.host, says.word].filter(Boolean).join(' · ')}
      </Text>
    </HStack>
  );
}

function Sent({state, says, text, said, more, agents = [], onClear}: {state: Given['state']; says: Says; text: string; said: string; more?: string; agents?: Started[]; onClear?: (button: HTMLElement, isKeys: boolean) => void}) {
  // A phone's line has no room for both: what came of the task stands under its words.
  const {isMobile} = useAppShellMobile();
  const came = (
    <Text type="supporting" color="secondary" textWrap="nowrap" display="block">
      {said}
    </Text>
  );
  return (
    <VStack gap={1} data-given={state}>
      <SentFiles text={text} />
      <HStack gap={2} vAlign="center">
        {dot(says)}
        <StackItem size="fill" style={{minWidth: 0}}>
          <Text display="block" maxLines={1} hasTruncateTooltip={false}>
            {plain(text)}
          </Text>
          {isMobile && came}
        </StackItem>
        {/* One line: the task's text is what gives way, with its ellipsis. */}
        {!isMobile && came}
        {onClear && <IconButton label={`Clear from the list: ${plain(text)}`} tooltip="Clear from the list; the work goes on" size="sm" variant="ghost" icon={<Icon icon={X} />} data-clear="" onClick={event => onClear(event.currentTarget, event.detail === 0)} />}
      </HStack>
      {more && (
        <Text type="supporting" color="secondary" display="block" wordBreak="break-word">
          {more}
        </Text>
      )}
      {startedTree(agents).map(({agent, depth}) => (
        <AgentRow key={agent.id} agent={agent} depth={depth} />
      ))}
    </VStack>
  );
}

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
 * Without `isPrompt`, only what was sent and what did not go through. A field that has the focus
 * stays, so none is taken from under the person typing.
 */
export function GiveTask({
  given,
  skew,
  isPrompt,
  isDialog,
  isAboveSteps,
  onSent,
  titleRow,
}: {
  given: NonNullable<Board['given']>;
  skew: number;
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
  // Cleared here: the line goes at the press. A reason: the hub did not take it, and it is back.
  const [cleared, setCleared] = useState<Readonly<Record<string, string | null>>>({});
  const listed = given.sent.filter(g => cleared[g.id] !== null);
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
  const {isFocused, onFocus, onBlur} = useHeldFocus();
  const text = composed(draft, files);
  const isSending = mine?.phase === 'saving';
  const isUp = given.coordinator !== null;
  const canSend = text !== '' && isUp && !isSending && !isUploading(files);
  const {isMobile} = useAppShellMobile();
  const field = useRef<HTMLTextAreaElement>(null);
  const scrolls = useRef<HTMLDivElement>(null);
  const seen = useSeen();
  useKeptInSight(scrolls, isDialog && isMobile ? seen : null);
  const hasField = isPrompt || isFocused;
  const pressed = useRef<string>(undefined);
  const isTaken = (mine?.phase === 'sent' && mine.press === pressed.current) || given.sent.some(g => g.press === pressed.current);
  useEffect(() => {
    if (!pressed.current || !isTaken) return;
    pressed.current = undefined;
    onSent?.();
  }, [isTaken, onSent]);

  const send = () => {
    if (!canSend) return;
    // The same text after a failure is the same press: the hub may have taken it.
    const press = mine?.phase === 'failed' && mine.answer === text ? mine.press : pressId();
    pressed.current = press;
    answers.press({ask: NEW_TASK, press, answer: text, approve: false});
  };
  // Until the board lists it.
  const onItsWay = isSending ? 'Sending…' : mine?.phase === 'sent' && !given.sent.some(g => g.press === mine.press) ? 'Sent' : null;

  const isFailed = mine?.phase === 'failed' && mine.answer === text;
  // The window lists nothing: only the prompt, and a send that failed.
  const isListed = !isDialog && (onItsWay !== null || listed.length > 0);
  if (!hasField && !isFailed && !isListed) return null;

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
      The coordinator splits it up and starts the agents.
    </Text>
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
            <Button key={example} label={example} variant="secondary" size="sm" style={CHIP} onClick={() => take(example)} />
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
        {titleRow?.(isMobile ? <ChatSendButton isDisabled={!canSend} onSend={send} style={{...ROUND_SEND, minWidth: 44, minHeight: 44}} /> : null)}
        <VStack ref={scrolls} gap={3} style={{padding: '8px 20px 16px', ...(isMobile && {minHeight: 0, overflowY: 'auto'})}}>
          {composer}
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
          <Heading level={2} justify="center" style={HEADING}>
            {ASKS}
          </Heading>
          {composer}
          {helper}
          {examples}
        </VStack>
      )}
      {notes}
      {isListed && (
        <VStack gap={2} aria-live="polite">
          {/* Without the field above, the lines say what they are. */}
          {!hasField && <Heading level={5} accessibilityLevel={2} color="secondary">Sent to the coordinator</Heading>}
          {onItsWay && <Sent state="sent" says={taskSays({state: 'sent'})} text={mine!.answer} said={onItsWay} />}
          {listed.map(g => (
            <Sent
              key={g.id}
              state={g.state}
              says={taskSays(g)}
              text={g.text}
              said={`${taskSays(g).word} · ${age(Date.now() + skew - Date.parse(g.since))} ago`}
              agents={g.agents}
              more={cleared[g.id] ? `Not cleared: ${cleared[g.id]}` : g.answer ? g.answer : g.state === 'late' || g.state === 'dead' ? SAID[g.state] : undefined}
              onClear={(button, isKeys) => clear(g.id, button, isKeys)}
            />
          ))}
        </VStack>
      )}
    </VStack>
  );
}
