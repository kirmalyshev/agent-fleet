// Panes (#1465, #1714): the coordinator and the leads as tabs, one of their panes under them or up to
// three split, and the focused agent's question as one line. A phone has a list, and each agent a screen.
import {Fragment, useEffect, useLayoutEffect, useRef, useState, type ComponentProps} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {Icon} from '@astryxdesign/core/Icon';
import {IconButton} from '@astryxdesign/core/IconButton';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {List, ListItem} from '@astryxdesign/core/List';
import {useMediaQuery} from '@astryxdesign/core/hooks';
import {ResizeHandle, useResizable} from '@astryxdesign/core/Resizable';
import {StatusDot} from '@astryxdesign/core/StatusDot';
import {Tab, TabList} from '@astryxdesign/core/TabList';
import {Heading, Text} from '@astryxdesign/core/Text';
import {ChevronLeft, CircleCheck, Columns2, Info, MessageCircleQuestion, Rows2, X} from 'lucide-react';
import {folded} from '../answers.ts';
import {age, type Board} from '../board.ts';
import {offerTalk, openPanel} from '../BoardKeys.tsx';
import {CommandBlock} from '../CommandBlock.tsx';
import {inboxItems, inboxOrder, type Item} from '../inbox.ts';
import {cardOf, setCard, useAnswers, useKept} from '../inboxStore.ts';
import {plain} from '../attach.ts';
import {hasMessageField} from '../composing.ts';
import {spoken} from '../keys.ts';
import {PaneTerm} from '../PaneTerm.tsx';
import {PlainWords} from '../PlainWords.tsx';
import {useKeptInSight, useSeen} from '../seen.ts';
import {TitleStart} from '../StartNew.tsx';
import {fill, shortName, shownOf, type Seat, type Slot} from '../panes.ts';
import {load, save, TALK_SEEN} from '../storage.ts';
import {added, beside, MOST, shows, without} from '../splits.ts';
import {nextWaiting, note, ordered, rowOf, talkKey, type Row, type Seen} from '../talk.ts';
import {StateMark} from '../StateMark.tsx';
import {readAt, useAsked} from '../useAsked.ts';
import {AskCard, markMoved, useActions, useBoardTruth, useCardGuards} from './Inbox.tsx';

/** Kept while the page lives: a phone draws its list and an agent's screen apart. */
let keptSlots: Slot[] = [];
let previous: string | null = null;
let current: string | null = null;
/** Set by a key, so the focus follows to what the person came for: the question, or the terminal. */
let wantsFocus: 'shown' | 'terminal' | null = null;
/** The panes on a wide screen, kept like the slots; side by side until a split goes down. */
let keptSplit = {panes: [] as string[], isStacked: false};
/** The narrowest and the lowest a split is dragged to. */
const LEAST = {width: 260, height: 160};

const focusTerminal = () => document.querySelector<HTMLElement>('[data-talk] [data-focused] [data-pane] textarea')?.focus();
const addressOf = (key: string) => `#panes/${encodeURIComponent(key)}`;
/** The split whose terminal has the focus. A second chord can come before the page has drawn the first. */
const focusedSplit = () => document.activeElement?.closest('.xterm')?.closest<HTMLElement>('[data-talk] [data-split]')?.dataset.split;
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

/** The mark says the state by its shape, and the word says it to whoever cannot see the shape. */
function TalkMark({row}: {row: Row}) {
  return <StateMark state={row.state} label={row.ask ? 'needs you' : row.word} />;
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
function Shown({slot, token, split, about, below, isPhone, hasField, stateAt, composerSlot}: {slot: Slot; token: string} & Pick<ComponentProps<typeof PaneTerm>, 'split' | 'about' | 'below' | 'isPhone' | 'hasField' | 'stateAt' | 'composerSlot'>) {
  const {seat, isGone, replaced} = slot;
  const why = isGone ? 'It is down or no longer a lead.' : seat.reason;
  // What is typed on after the terminal went is for nobody, and works none of the page's keys: the
  // place keeps the focus until a click or Escape.
  const place = useRef<HTMLDivElement>(null);
  const hadFocus = useRef(false);
  useLayoutEffect(() => {
    const node = place.current!;
    if (!hadFocus.current || node.contains(document.activeElement)) return;
    // Only now can it take the focus: a click on a pane does not give it to the place.
    node.tabIndex = -1;
    node.focus();
  }, [why, seat.agent, seat.life]);
  return (
    <div
      ref={place}
      data-keeps-keys=""
      style={{height: '100%', outline: 'none'}}
      onFocus={() => (hadFocus.current = true)}
      onBlur={event => {
        if (event.currentTarget.contains(event.relatedTarget as Node) || !(event.target as Node).isConnected) return;
        hadFocus.current = false;
        event.currentTarget.removeAttribute('tabindex');
      }}>
      <VStack gap={1} height="100%" style={why ? {overflowY: 'auto'} : undefined}>
        {replaced && <Text type="supporting">{`Replaced: this was ${shortName(replaced)}.`}</Text>}
        {why ? (
          <>
            {split && (
              <HStack gap={1} vAlign="center">
                {split.name}
                <StackItem size="fill">
                  <HStack gap={1} hAlign="end">
                    {split.tools}
                  </HStack>
                </StackItem>
              </HStack>
            )}
            {about}
            <Text color="secondary">{`No terminal: ${why}`}</Text>
            {!isGone &&
              seat.commands?.map(of => (
                <VStack key={of.command} gap={0.5}>
                  {of.says && <Text>{of.says}</Text>}
                  <CommandBlock of={of} />
                </VStack>
              ))}
            {!isGone && seat.price && <Text color="secondary">{seat.price}</Text>}
            {below}
          </>
        ) : (
          <div style={{flex: 1, minHeight: 0}}>
            <PaneTerm key={`${seat.agent} ${seat.life}`} agent={seat.agent} life={seat.life} token={token} remote={seat.remote ? seat.host : undefined} split={split} about={about} below={below} isPhone={isPhone} hasField={hasField} isBlocked={seat.state === 'blocked'} stateAt={stateAt} composerSlot={composerSlot} />
          </div>
        )}
      </VStack>
    </div>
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
  // When the states in the slots were asked for.
  const [stateAt, setStateAt] = useState(0);
  useEffect(() => {
    if (!answer) return;
    setSlots((keptSlots = fill(keptSlots, answer.panes)));
    setStateAt(readAt('/board/panes', token));
  }, [answer, token]);

  const mine = useAnswers();
  const kept = useKept();
  const actions = useActions();
  useBoardTruth(board, askedAt);
  useCardGuards();
  const {live, sent} = inboxItems(board.inbox ?? [], '', Date.now() + skew, id => mine[id] !== undefined || kept.cards[id]?.isChanging === true);
  // Not the page's copy of a card the hub lists no more (#3114): nobody is asked by it.
  const open = live.filter(item => !item.isKept && !folded(item, mine[item.id]));

  // A phone on its list shows nobody.
  const shown = isPhone && asked === null ? undefined : shownOf(slots, asked);
  const shownKey = shown?.key ?? null;
  // Asked for by its address and not in the list: said, and nobody is opened in its place.
  // Asked of the list as it is with the last answer, which the slots take a render later.
  const missing = asked !== null && !shown && !!answer && !shownOf(fill(slots, answer.panes), asked) ? `${shortName(asked)} has no terminal here` : null;
  // No split below 900 px: the focused pane alone, and the others wait for a wider window.
  const canSplit = useMediaQuery('(min-width: 900px)') && !isPhone;
  const [split, setSplit] = useState(keptSplit);
  const panes = shows(split.panes, current, shownKey);
  const onScreen = !shownKey ? [] : canSplit ? panes : [shownKey];
  const isSplit = onScreen.length > 1;

  const [seen, setSeen] = useState(readSeen);
  useEffect(() => {
    if (!slots.length) return;
    const next = note(readSeen(), slots, open, onScreen, Date.now());
    save(TALK_SEEN, JSON.stringify(next));
    setSeen(next);
  }, [slots, board, onScreen.join(' ')]);

  // The room the panes are in, and how many they are which way: a change of either moves them.
  const area = useRef<HTMLDivElement>(null);
  const shape = `${onScreen.length} ${split.isStacked}`;
  const [space, setSpace] = useState<{px: number; shape: string} | null>(null);
  const shared = useRef<typeof space>(null);
  useEffect(() => {
    if (!isSplit || !area.current) return void (shared.current = null);
    const watch = new ResizeObserver(([{contentRect}]) => setSpace({px: split.isStacked ? contentRect.height : contentRect.width, shape}));
    watch.observe(area.current);
    return () => watch.disconnect();
  }, [isSplit, shape]);
  const least = split.isStacked ? LEAST.height : LEAST.width;
  const most = space?.shape === shape ? Math.max(least, space.px - (onScreen.length - 1) * least) : undefined;
  const bounds = {defaultSize: 400, minSize: least, ...(most !== undefined && {maxSize: most}), direction: split.isStacked ? 'vertical' : 'horizontal'} as const;
  // The last pane takes what these two leave.
  const first = useResizable(bounds);
  const second = useResizable(bounds);
  const sizes = [first, second];
  // Each one's part of the space, noted while the two agree: a smaller space cuts a size before it is scaled.
  const parts = useRef<number[]>([]);
  useEffect(() => {
    if (space && shared.current === space) parts.current = sizes.map(region => region.size / space.px);
  });
  // Only now do the two take this space's limit: asked before, they would be cut to the last one's. A new
  // shape shares it out evenly; a new width or height keeps what was dragged.
  useEffect(() => {
    if (!space || space.shape !== shape) return;
    const was = shared.current;
    sizes.forEach((region, i) => region.resize(space.px * (was?.shape === shape ? parts.current[i] : 1 / onScreen.length)));
    shared.current = space;
  }, [space]);

  const [held, setHeld] = useState<string[] | null>(null);
  const rows = ordered(slots.map(slot => rowOf(slot, open, seen)), held);
  // Its own question: an open one, else the answer on its way or just given, with its Undo. An open one
  // of the hub's goes before a kept copy, whose failed press is drawn once no other stands in its place.
  const theirs = shown ? [...inboxOrder(live).now, ...live, ...sent].filter(item => item.ask.by === shown.seat.agent) : [];
  const card: Item | undefined = theirs.find(item => !item.isKept && !item.answer) ?? theirs[0];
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

  // Under the panes and their question on a computer: the focused pane puts its composer there.
  const [composerSlot, setComposerSlot] = useState<HTMLDivElement | null>(null);
  const [isLimitsOpen, setLimitsOpen] = useState(false);
  const go = (key: string, to: 'shown' | 'terminal' = 'shown') => {
    // A pane already on the screen takes the focus at once, and the address follows it: the next key
    // typed must not land in the pane just left.
    const there = document.querySelector<HTMLElement>(`[data-talk] [data-split="${CSS.escape(key)}"] .xterm textarea`);
    if (there) {
      if (key === shownKey && to === 'shown') return focusShown();
      wantsFocus = key === shownKey ? null : to;
      return there.focus();
    }
    if (key === shownKey) return to === 'shown' ? focusShown() : focusTerminal();
    wantsFocus = to;
    location.hash = `panes/${encodeURIComponent(key)}`;
  };
  const keep = (next: typeof split) => setSplit((keptSplit = next));
  const splitOff = (isStacked: boolean) => {
    const from = focusedSplit() ?? shownKey;
    if (!from) return;
    const more = added(panes, from, rows.map(r => r.key));
    // With no room or nobody to add, the panes there are turn.
    keep({panes: more?.panes ?? panes, isStacked});
    if (more) go(more.key, 'terminal');
  };
  const close = (key: string) => {
    const less = without(panes, key);
    if (!less) return;
    keep({...split, panes: less.panes});
    const here = focusedSplit() ?? shownKey!;
    go(key === here || !less.panes.includes(here) ? less.next : here, 'terminal');
  };
  useEffect(() => {
    if (!shownKey) return;
    if (panes !== split.panes) keep({...split, panes});
    if (shownKey !== current) {
      // A digit pressed right after a move must not answer a card nobody read.
      if (current) markMoved();
      previous = current;
      current = shownKey;
    }
    if (wantsFocus === 'shown') focusShown();
    else if (wantsFocus === 'terminal') focusTerminal();
    // The address moved by itself, as Back does: typing must not stay in a pane no longer focused.
    else if (location.hash === addressOf(shownKey) && document.activeElement?.closest('[data-talk] [data-split]:not([data-focused])')) focusTerminal();
    wantsFocus = null;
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
      // Where nothing splits, its chords are the program's.
      if ((key.do === 'split' || key.do === 'beside' || key.do === 'close') && !canSplit) return;
      // With no composer, or nothing to read back, the chord is the program's.
      const mine = key.do === 'compose' ? '[data-composer] textarea' : key.do === 'read' ? '[data-can-read]' : null;
      const target = mine && (document.querySelector<HTMLElement>(`[data-talk] [data-focused] ${mine}`) ?? document.querySelector<HTMLElement>(`[data-talk] ${mine}`));
      if (mine && !target) return;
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
      if (key.do === 'compose') target!.focus();
      if (key.do === 'read') target!.dispatchEvent(new Event('toggle-read'));
      // A held key splits or closes once.
      if (key.do === 'split' && !event.repeat) splitOff(key.isStacked);
      const here = focusedSplit() ?? shownKey;
      if (key.do === 'close' && !event.repeat && here) close(here);
      if (key.do === 'beside' && here) go(beside(panes, here, key.step), 'terminal');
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
        {missing && <Text>{`${missing}.`}</Text>}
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

  const word = (r: Row) => [r.slot.seat.domain, r.word].filter(Boolean).join(' · ');
  const tool = (label: string, chord: string, icon: typeof X, run: () => void) => (
    <IconButton size="sm" variant="ghost" label={label} tooltip={`${label} (${spoken(chord)})`} icon={<Icon icon={icon} />} onClick={run} />
  );
  const tools = (r: Row) =>
    canSplit && (
      <>
        {r.key === shownKey && panes.length < MOST && rows.length > panes.length && (
          <>
            {tool('Split right', 'alt+d', Columns2, () => splitOff(false))}
            {tool('Split down', 'alt+shift+d', Rows2, () => splitOff(true))}
          </>
        )}
        {isSplit && tool(`Close ${r.name}`, 'alt+w', X, () => close(r.key))}
      </>
    );
  // A phone's screen names its agent beside Back. One pane on a computer is named by its tab, and a
  // split by the start of its one row.
  const header = (r: Row) => (
    <HStack gap={2} vAlign="center" wrap="wrap" padding={2}>
      <IconButton label="Back" variant="secondary" icon={<Icon icon={ChevronLeft} />} onClick={() => (location.hash = 'panes')} />
      <TalkMark row={r} />
      <Heading level={2}>{r.name}</Heading>
      <Text color="secondary">{word(r)}</Text>
      {rows.some(o => o.key !== r.key && o.state === 'asking') && (
        <Text type="supporting" color="secondary">{`${rows.filter(o => o.key !== r.key && o.state === 'asking').length} more waiting`}</Text>
      )}
    </HStack>
  );
  const named = (r: Row) => (
    <HStack gap={1} vAlign="center" style={{minWidth: 0, flexShrink: 1}}>
      <TalkMark row={r} />
      <Heading level={4} accessibilityLevel={2} maxLines={1}>
        {r.name}
      </Heading>
      <Text type="supporting" color="secondary" maxLines={1}>
        {word(r)}
      </Text>
    </HStack>
  );
  const about = (r: Row) => (
    <HStack gap={2} vAlign="center">
      <Text type="supporting" color="secondary">
        {word(r)}
      </Text>
      {tools(r)}
    </HStack>
  );
  // With a phone's keyboard up for the terminal, its lines are what is left of the screen.
  const line = card && !hasCard && !room && <QuestionLine item={card} isAnswered={isAnswered} isPhone={isPhone} onOpen={openCard} />;
  const isHidden = !!(room && hasCard && isAnswering);
  const main = shown && (
    <VStack gap={1} height="100%" style={{minWidth: 0}}>
      <div ref={area} style={{flex: isHidden ? 'none' : 1, minHeight: 0, display: 'flex', flexDirection: split.isStacked ? 'column' : 'row', overflow: 'auto'}}>
        {onScreen.map((key, i) => {
          const r = rows.find(o => o.key === key);
          if (!r) return null;
          const isFocused = key === shownKey;
          const size = i < onScreen.length - 1 ? sizes[i].size : null;
          return (
            <Fragment key={key}>
              {i > 0 && <ResizeHandle direction={split.isStacked ? 'vertical' : 'horizontal'} hasDivider label="Resize the split" resizable={sizes[i - 1].props} />}
              <div
                data-split={key}
                data-focused={isFocused ? '' : undefined}
                role={isSplit ? 'group' : undefined}
                aria-label={isSplit ? r.name : undefined}
                // Where typing goes, the address follows: the accent and the question agree with it. A button
                // of another pane, such as its Close, moves neither.
                onFocus={event => location.hash !== addressOf(key) && (event.target as Element).closest('.xterm') && location.replace(addressOf(key))}
                style={{
                  display: 'flex',
                  flexDirection: 'column',
                  gap: 'var(--spacing-1)',
                  flex: size === null ? '1 1 0' : `0 1 ${size}px`,
                  minWidth: split.isStacked || !isSplit ? 0 : LEAST.width,
                  minHeight: split.isStacked && isSplit ? LEAST.height : 0,
                  ...(isSplit && {border: `2px solid ${isFocused ? 'var(--color-accent)' : 'transparent'}`}),
                }}>
                {isPhone && header(r)}
                <div style={{flex: 1, minHeight: 0, paddingInline: isSplit ? 'var(--spacing-1)' : 'var(--spacing-2)', ...(isHidden && {display: 'none'})}}>
                  <Shown slot={r.slot} token={token} split={isSplit ? {name: named(r), tools: tools(r), isFocused} : undefined} about={isPhone || isSplit ? undefined : about(r)} below={isSplit ? undefined : line} isPhone={isPhone} hasField={isPhone || hasMessageField(!!board.pane_message_field)} stateAt={stateAt} composerSlot={!isPhone && isFocused ? composerSlot : undefined} />
                </div>
              </div>
            </Fragment>
          );
        })}
      </div>
      {isSplit && line && <div style={{paddingInline: 'var(--spacing-2)'}}>{line}</div>}
      {card && hasCard && (
        <div
          ref={question}
          style={{overflowY: 'auto', padding: 'var(--spacing-2)', ...(!room ? {maxHeight: '45%'} : isAnswering ? {flex: '1 1 auto', minHeight: 0} : {display: 'none'})}}>
          {answerFor(card)}
        </div>
      )}
      {!isPhone && <div ref={setComposerSlot} style={{paddingInline: 'var(--spacing-2)'}} />}
    </VStack>
  );

  if (isPhone) {
    return (
      <div
        data-talk=""
        onFocus={event => setAnswering(!!question.current?.contains(event.target))}
        style={room ? {position: 'fixed', insetInline: 0, top: room.top, height: room.height, zIndex: 1, background: 'var(--color-background-body)'} : {height: '100%'}}>
        {main}
      </div>
    );
  }
  // The hosts that have a terminal here are the hub's own; only another one is worth its name.
  const here = new Set(slots.filter(s => !s.seat.reason && !s.seat.remote).map(s => s.seat.host));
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
            herdr, tmux and Orca panes; some panes, such as Orca’s, are only their screen, read about once a second. A pane of another computer is read once that is turned on there, and typed into only where that computer says so, with no files and no history. No mouse. History is
            the recent output, read when you ask. The browser keeps some shortcuts, such as Ctrl+W.
          </Text>
        </div>
      )}
      <StackItem size="fill" style={{minHeight: 0}}>
        {main || (missing && <EmptyState headingLevel={2} title={missing} description="Choose one from the list." />)}
      </StackItem>
    </div>
  );
}
