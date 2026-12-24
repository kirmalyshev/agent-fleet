// Panes (#1465, #1714): the coordinator and the leads as tabs, one of their panes under them, and the
// question of that agent as one line under it. A phone has a list, and each agent a screen of its own.
import {useEffect, useRef, useState, type ReactNode} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {Icon} from '@astryxdesign/core/Icon';
import {IconButton} from '@astryxdesign/core/IconButton';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {List, ListItem} from '@astryxdesign/core/List';
import {Spinner} from '@astryxdesign/core/Spinner';
import {StatusDot} from '@astryxdesign/core/StatusDot';
import {Tab, TabList} from '@astryxdesign/core/TabList';
import {Heading, Text} from '@astryxdesign/core/Text';
import {ChevronLeft, Circle, CircleCheck, Info, MessageCircleQuestion, Minus} from 'lucide-react';
import {folded} from '../answers.ts';
import {age, type Board} from '../board.ts';
import {offerTalk, openPanel} from '../BoardKeys.tsx';
import {inboxItems, inboxOrder, type Item} from '../inbox.ts';
import {cardOf, setCard, useAnswers, useKept} from '../inboxStore.ts';
import {plain} from '../attach.ts';
import {PaneTerm} from '../PaneTerm.tsx';
import {PlainWords} from '../PlainWords.tsx';
import {useKeptInSight, useSeen} from '../seen.ts';
import {TitleStart} from '../StartNew.tsx';
import {fill, shortName, shownOf, type Seat, type Slot} from '../panes.ts';
import {load, save, TALK_SEEN} from '../storage.ts';
import {nextWaiting, note, ordered, rowOf, talkKey, type Row, type Seen, type TalkState} from '../talk.ts';
import {useAsked} from '../useAsked.ts';
import {AskCard, markMoved, useActions, useBoardTruth, useCardGuards} from './Inbox.tsx';

/** Kept while the page lives: a phone draws its list and an agent's screen apart. */
let keptSlots: Slot[] = [];
let previous: string | null = null;
let current: string | null = null;
/** Set by a key, so the focus follows to what the person came for. */
let wantsFocus = false;

const focusTerminal = () => document.querySelector<HTMLElement>('[data-talk] [data-pane] textarea')?.focus();
/** The open question of the shown agent, as its card or its line's Answer; else its terminal. */
const focusShown = () => {
  const question = document.querySelector<HTMLElement>('[data-talk] [data-card][data-open]') ?? document.querySelector<HTMLElement>('[data-talk] [data-answer]');
  if (question) question.focus();
  else focusTerminal();
};

const readSeen = (): Record<string, Seen> => {
  try {
    return JSON.parse(load(TALK_SEEN) ?? '{}');
  } catch {
    return {};
  }
};

const MARKS: Record<Exclude<TalkState, 'working'>, {icon: typeof Circle; hue: string}> = {
  asking: {icon: MessageCircleQuestion, hue: 'orange'},
  done: {icon: CircleCheck, hue: 'green'},
  read: {icon: CircleCheck, hue: 'gray'},
  idle: {icon: Circle, hue: 'gray'},
  none: {icon: Minus, hue: 'gray'},
};

/** The mark says the state by its shape, and the word says it to whoever cannot see the shape. */
function TalkMark({row}: {row: Row}) {
  const word = row.ask ? 'needs you' : row.word;
  if (row.state === 'working') return <Spinner size="sm" aria-label={word} />;
  const {icon: Shape, hue} = MARKS[row.state];
  return (
    <span role="img" aria-label={word} title={word} style={{display: 'inline-flex', color: `var(--color-icon-${hue})`}}>
      <Shape size={16} />
    </span>
  );
}

const Unread = () => <StatusDot variant="neutral" label="Unread" style={{backgroundColor: 'var(--color-icon-blue)'}} />;

/** The shown agent's question in one line, so the terminal keeps its height. */
function QuestionLine({item, isAnswered, isPhone, onOpen}: {item: Item; isAnswered: boolean; isPhone: boolean; onOpen: () => void}) {
  // The buttons keep their words; only the question is cut.
  const finger = {flexShrink: 0, ...(isPhone && {height: 44})};
  return (
    <HStack gap={2} vAlign="center" paddingBlock={1} data-ask-line={item.id}>
      <span style={{display: 'inline-flex', flexShrink: 0, color: `var(--color-icon-${isAnswered ? 'green' : 'orange'})`}}>
        {isAnswered ? <CircleCheck size={16} /> : <MessageCircleQuestion size={16} />}
      </span>
      <StackItem size="fill" style={{minWidth: 0}}>
        <Text maxLines={1} hasTruncateTooltip="below">
          {isAnswered ? `Answered: ${plain(item.answer!.answer)}` : <PlainWords text={item.ask.question} />}
        </Text>
      </StackItem>
      <Button size="sm" variant={isAnswered ? 'ghost' : 'primary'} label={isAnswered ? 'Change' : 'Answer'} data-answer={isAnswered ? undefined : ''} style={finger} onClick={onOpen} />
      <Button size="sm" variant="ghost" label="Open in Inbox" href={`#inbox/${encodeURIComponent(item.id)}`} style={finger} />
    </HStack>
  );
}

/** A link, so Enter on the row J and K marked opens it, and so does a Cmd-click. */
function AgentRow({row, isSelected}: {row: Row; isSelected: boolean}) {
  return (
    <ListItem
      label={
        <Text weight={row.isUnread ? 'bold' : 'normal'} maxLines={1} hasTruncateTooltip="below">
          {row.name}
        </Text>
      }
      description={
        <Text type="supporting" color={row.isUnread ? 'primary' : 'secondary'} maxLines={1} hasTruncateTooltip="below">
          <PlainWords text={row.second} />
        </Text>
      }
      startContent={<TalkMark row={row} />}
      endContent={
        <HStack gap={1} vAlign="center">
          {row.since !== null && (
            <Text type="supporting" color="secondary" hasTabularNumbers>
              {age(Date.now() - row.since)}
            </Text>
          )}
          {row.isUnread && <Unread />}
        </HStack>
      }
      isSelected={isSelected}
      href={`#panes/${encodeURIComponent(row.key)}`}
    />
  );
}

/** One agent's terminal, or why there is none. */
function Shown({slot, token, below}: {slot: Slot; token: string; below: ReactNode}) {
  const {seat, isGone, replaced} = slot;
  const why = isGone ? 'It is down or no longer a lead.' : seat.reason;
  return (
    <VStack gap={1} height="100%">
      {replaced && <Text type="supporting">{`Replaced: this was ${shortName(replaced)}.`}</Text>}
      {why ? (
        <>
          <Text color="secondary">{`No terminal: ${why}`}</Text>
          {below}
        </>
      ) : (
        <div style={{flex: 1, minHeight: 0}}>
          <PaneTerm key={`${seat.agent} ${seat.life}`} agent={seat.agent} token={token} below={below} />
        </div>
      )}
    </VStack>
  );
}

type Props = {board: Board; token: string; skew: number; askedAt: number; asked: string | null};

export function PanesTab({board, token, skew, askedAt, asked}: Props) {
  const isPhone = useAppShellMobile().isMobile;
  // With a phone's keyboard up, an agent's screen is what is seen above it (#1669). The pane keeps its size.
  const covered = useSeen();
  const room = isPhone ? covered : null;
  // Whether the keyboard is the question's: it then has the room, else the terminal has.
  const [isAnswering, setAnswering] = useState(false);
  const question = useRef<HTMLDivElement>(null);
  useKeptInSight(question, room);
  const answer = useAsked<{panes: Seat[]}>('/board/panes', token, 3000);
  const [slots, setSlots] = useState(keptSlots);
  useEffect(() => {
    if (answer) setSlots((keptSlots = fill(keptSlots, answer.panes)));
  }, [answer]);

  const mine = useAnswers();
  const kept = useKept();
  const actions = useActions();
  useBoardTruth(board, askedAt);
  useCardGuards();
  const {live, sent} = inboxItems(board.inbox ?? [], '', Date.now() + skew, id => mine[id] !== undefined || kept.cards[id]?.isChanging === true);
  const open = live.filter(item => !folded(item, mine[item.id]));

  // A phone on its list shows nobody.
  const shown = isPhone && asked === null ? undefined : shownOf(slots, asked);
  const shownKey = shown?.key ?? null;
  const [seen, setSeen] = useState(readSeen);
  useEffect(() => {
    if (!slots.length) return;
    const next = note(readSeen(), slots, open, shownKey, Date.now());
    save(TALK_SEEN, JSON.stringify(next));
    setSeen(next);
  }, [slots, board, shownKey]);

  const [held, setHeld] = useState<string[] | null>(null);
  const rows = ordered(slots.map(slot => rowOf(slot, open, seen)), held);
  const row = rows.find(r => r.key === shownKey);
  // Its own question: an open one, else the answer on its way or just given, with its Undo.
  const card: Item | undefined = shown && [...inboxOrder(live).now, ...live, ...sent].find(item => item.ask.by === shown.seat.agent);
  // The card is under the terminal only once asked for, while a press is on its way with its Undo,
  // and to say a press was not saved.
  const [opened, setOpened] = useState<string | null>(null);
  const isFailed = !!card && mine[card.id]?.phase === 'failed';
  const isChanging = !!card && !!kept.cards[card.id]?.isChanging;
  const isOnTheWay = !!card && !!folded(card, mine[card.id]);
  const isAnswered = !!card && !isOnTheWay && !!card.answer && !isChanging && !isFailed;
  const isAsking = !!card && !isOnTheWay && !isAnswered && (opened === card.id || isChanging || isFailed);
  const hasCard = isAsking || isOnTheWay;
  useEffect(() => {
    if (opened && (card?.id !== opened || isOnTheWay || isAnswered)) setOpened(null);
  }, [opened, card?.id, isOnTheWay, isAnswered]);
  const openCard = () => {
    if (!card) return;
    if (isAnswered) setCard(card.id, {isChanging: true});
    setOpened(card.id);
    requestAnimationFrame(() => document.querySelector<HTMLElement>('[data-talk] [data-card][data-open]')?.focus());
  };
  const closeCard = () => {
    setOpened(null);
    if (card) setCard(card.id, {isChanging: false});
    requestAnimationFrame(() => document.querySelector<HTMLElement>('[data-talk] [data-answer]')?.focus());
  };

  const [isLimitsOpen, setLimitsOpen] = useState(false);
  const go = (key: string) => {
    if (key === shownKey) return focusShown();
    wantsFocus = true;
    location.hash = `panes/${encodeURIComponent(key)}`;
  };
  useEffect(() => {
    if (!shownKey) return;
    if (shownKey !== current) {
      // A digit pressed right after a move must not answer a card nobody read.
      if (current) markMoved();
      previous = current;
      current = shownKey;
    }
    if (wantsFocus) focusShown();
    wantsFocus = false;
  }, [shownKey]);

  // The command menu is the jump by name.
  useEffect(() => offerTalk({agents: rows.map(r => ({key: r.key, name: r.name, detail: r.slot.seat.host})), go}));

  useEffect(() => {
    const isMac = /Mac|iPhone|iPad/.test(navigator.platform);
    const onKey = (event: KeyboardEvent) => {
      // Escape closes the card; in the terminal it is the program's, and a note field closes first.
      if (event.key === 'Escape' && isAsking && !event.isComposing && !document.querySelector('dialog[open]') && !(event.target as Element).closest('.xterm') && cardOf(card!.id).note === undefined) {
        event.preventDefault();
        event.stopPropagation();
        return closeCard();
      }
      const key = talkKey(event, isMac);
      // A dialog's own keys come before anything under it.
      if (!key || document.querySelector('dialog[open]')) return;
      // Outside the terminal the board takes it, as on every tab.
      if (key.do === 'menu' && !(event.target as Element).closest('.xterm')) return;
      // Before the terminal, which would send it on.
      event.preventDefault();
      event.stopPropagation();
      if (key.do === 'row' && rows[key.n - 1]) go(rows[key.n - 1].key);
      if (key.do === 'next') {
        const next = nextWaiting(rows, shownKey);
        if (next) go(next);
      }
      if (key.do === 'back' && previous) go(previous);
      if (key.do === 'menu') openPanel('menu');
      if (key.do === 'terminal') focusTerminal();
      if (key.do === 'help') openPanel('help');
    };
    window.addEventListener('keydown', onKey, true);
    return () => window.removeEventListener('keydown', onKey, true);
  });

  // The answer itself too: the slots fill one render after it, and a screen reader would hear "Nobody".
  if (answer && !answer.panes.length && !slots.length) {
    return (
      <VStack gap={3} padding={4}>
        <HStack gap={3} vAlign="start">
          <StackItem size="fill">
            <Heading level={1}>Panes</Heading>
          </StackItem>
          <TitleStart />
        </HStack>
        <EmptyState headingLevel={2} title="Nobody to show" description="No coordinator or lead is up. Start one: agent-fleet coordinator claude" />
      </VStack>
    );
  }

  const list = (some: Row[]) => (
    <List hasDividers={isPhone}>
      {some.map(r => (
        <AgentRow key={r.key} row={r} isSelected={!isPhone && r.key === shownKey} />
      ))}
    </List>
  );
  const answerFor = (item: Item) => (
    <AskCard key={item.id} item={item} board={board} token={token} skew={skew} kept={kept.cards[item.id] ?? {}} mine={mine[item.id]} isMarked={false} actions={actions} isPhone={isPhone} />
  );

  if (isPhone && !shown) {
    const needs = rows.filter(r => r.state === 'asking');
    return (
      <VStack gap={4} padding={4}>
        <Heading level={1}>Panes</Heading>
        {needs.length > 0 && (
          <VStack gap={2}>
            <Heading level={5} accessibilityLevel={2} color="secondary">{`Needs you · ${needs.length}`}</Heading>
            {needs.map(r => (
              <VStack key={r.key} gap={1}>
                {list([r])}
                {r.ask && answerFor(r.ask)}
              </VStack>
            ))}
          </VStack>
        )}
        {list(rows.filter(r => r.state !== 'asking'))}
      </VStack>
    );
  }

  const header = row && (
    <HStack gap={2} vAlign="center" wrap="wrap" padding={2}>
      {isPhone && <IconButton label="Back" variant="secondary" icon={<Icon icon={ChevronLeft} />} onClick={() => (location.hash = 'panes')} />}
      <TalkMark row={row} />
      <Heading level={2}>{row.name}</Heading>
      <Text color="secondary">{[row.slot.seat.domain, row.word].filter(Boolean).join(' · ')}</Text>
      {isPhone && rows.some(r => r.key !== row.key && r.state === 'asking') && (
        <Text type="supporting" color="secondary">{`${rows.filter(r => r.key !== row.key && r.state === 'asking').length} more waiting`}</Text>
      )}
    </HStack>
  );
  // With a phone's keyboard up for the terminal, its lines are what is left of the screen.
  const line = card && !hasCard && !room && <QuestionLine item={card} isAnswered={isAnswered} isPhone={isPhone} onOpen={openCard} />;
  const main = shown && (
    <VStack gap={1} height="100%" style={{minWidth: 0}}>
      {header}
      <StackItem size="fill" style={{minHeight: 0, paddingInline: 'var(--spacing-2)', ...(room && hasCard && isAnswering && {display: 'none'})}}>
        <Shown key={shown.key} slot={shown} token={token} below={line} />
      </StackItem>
      {card && hasCard && (
        <div
          ref={question}
          style={{overflowY: 'auto', padding: 'var(--spacing-2)', ...(!room ? {maxHeight: '45%'} : isAnswering ? {flex: '1 1 auto', minHeight: 0} : {display: 'none'})}}>
          {answerFor(card)}
        </div>
      )}
    </VStack>
  );

  if (isPhone) {
    return (
      <div
        data-talk=""
        onFocus={event => setAnswering(!!question.current?.contains(event.target))}
        style={room ? {position: 'fixed', insetInline: 0, top: room.top, height: room.height, zIndex: 1, background: 'var(--color-background-body)'} : {height: '100dvh'}}>
        {main}
      </div>
    );
  }
  // The hosts that have a terminal here are the hub's own; only another one is worth its name.
  const here = new Set(slots.filter(s => !s.seat.reason).map(s => s.seat.host));
  return (
    <div data-talk="" style={{display: 'flex', flexDirection: 'column', height: '100%'}}>
      <HStack gap={3} vAlign="center" paddingInline={2} paddingBlock={1}>
        <Heading level={1}>Panes</Heading>
        <StackItem size="fill" style={{minWidth: 0}}>
          <div
            onPointerEnter={() => setHeld(rows.map(r => r.key))}
            onPointerLeave={() => setHeld(null)}
            onFocus={() => setHeld(was => was ?? rows.map(r => r.key))}
            onBlur={event => !event.currentTarget.contains(event.relatedTarget as Node) && setHeld(null)}>
            {/* The links move; there is nothing for onChange to do. */}
            <TabList value={shownKey ?? ''} onChange={() => {}} aria-label="Agents">
              {rows.map(r => (
                <Tab
                  key={r.key}
                  data-row=""
                  value={r.key}
                  label={r.name}
                  href={`#panes/${encodeURIComponent(r.key)}`}
                  icon={<TalkMark row={r} />}
                  selectedIcon={<TalkMark row={r} />}
                  endContent={
                    <HStack gap={1} vAlign="center">
                      {!here.has(r.slot.seat.host) && (
                        <Text type="supporting" color="secondary">
                          {r.slot.seat.host}
                        </Text>
                      )}
                      {r.state === 'asking' && r.since !== null && (
                        <Text type="supporting" color="secondary" hasTabularNumbers>
                          {age(Date.now() - r.since)}
                        </Text>
                      )}
                      {r.isUnread && <Unread />}
                    </HStack>
                  }
                />
              ))}
            </TabList>
          </div>
        </StackItem>
        <IconButton size="sm" variant="ghost" label="Limits" aria-expanded={isLimitsOpen} icon={<Icon icon={Info} />} onClick={() => setLimitsOpen(!isLimitsOpen)} />
        <TitleStart />
      </HStack>
      {isLimitsOpen && (
        <div style={{paddingInline: 'var(--spacing-3)'}}>
          <Text type="supporting" color="secondary">
            Only panes on the hub’s machine: herdr, tmux and Orca panes; an Orca pane is only its screen, read about once a second. No mouse. History is the recent output, read when
            you ask. The browser keeps some shortcuts, such as Ctrl+W.
          </Text>
        </div>
      )}
      <StackItem size="fill" style={{minHeight: 0}}>
        {main}
      </StackItem>
    </div>
  );
}
