import {createContext, Fragment, useContext, useEffect, useMemo, useLayoutEffect, useRef, useState, type CSSProperties, type KeyboardEvent, type ReactNode} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Banner} from '@astryxdesign/core/Banner';
import {Button} from '@astryxdesign/core/Button';
import {AspectRatio} from '@astryxdesign/core/AspectRatio';
import {Card} from '@astryxdesign/core/Card';
import {CheckboxInput} from '@astryxdesign/core/CheckboxInput';
import {Code} from '@astryxdesign/core/CodeBlock';
import {ClickableCard} from '@astryxdesign/core/ClickableCard';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Lightbox} from '@astryxdesign/core/Lightbox';
import {Link} from '@astryxdesign/core/Link';
import {Skeleton} from '@astryxdesign/core/Skeleton';
import {StatusDot} from '@astryxdesign/core/StatusDot';
import {Heading, Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import {Tooltip} from '@astryxdesign/core/Tooltip';
import {Star} from 'lucide-react';
import {AnswerCard} from '../AnswerCard.tsx';
import {Composer, SentFiles} from '../Attach.tsx';
import {isUploading, plain} from '../attach.ts';
import {folded, pressId, type Answer} from '../answers.ts';
import {age, type Board} from '../board.ts';
import {CommandBlock} from '../CommandBlock.tsx';
import {ExtLink} from '../ExtLink.tsx';
import {GiveTask} from '../GiveTask.tsx';
import {
  currentIndex, deurl, headingOf, inboxItems, inboxOrder, isEmptyInbox, isShort, layout, linkify, linksIn, listItem, namesManyRepos, needsNote, optParts, paragraphs, pickNext, recommendedIndex, refLabel, settling, shortText, shortUrl, splitCommands, takesTick, tickOf, urlsIn, webUrl, whyYou,
  type Ask, type Item,
} from '../inbox.ts';
import {answers, draftOf, cardOf, prune, setCard, setFilter, useAnswers, useKept, type Card as Kept} from '../inboxStore.ts';
import {codeParts} from '../findings.ts';
import {named} from '../keys.ts';
import {keepPictures, usePicture} from '../pictures.ts';
import {OpenPane, usePanes} from '../OpenPane.tsx';
import {PlainWords} from '../PlainWords.tsx';
import {markOf, StateMark} from '../StateMark.tsx';
import {FirstSteps} from '../FirstSteps.tsx';
import {firstSteps} from '../firstSteps.ts';
import {PhoneList} from '../PhoneInbox.tsx';
import {useGrowing} from '../useGrowing.ts';
import {Filter} from '../Filter.tsx';
import {TitleStart} from '../StartNew.tsx';
import {Caps} from '../KeyHint.tsx';

const short = (id: string) => id.split('/').pop() ?? id;
const cardElements = () => [...document.querySelectorAll<HTMLElement>('[data-card]')];
const cardElement = (ask: string) => cardElements().find(card => card.dataset.card === ask);

/** When the focus last moved to another card: no answer is taken right after. */
let movedAt = 0;

/** Focuses `card` at the top of the view; the line of an answer just given just above it stays in view (its Undo). */
function moveTo(card: HTMLElement, answered?: HTMLElement) {
  const above = answered ? card.getBoundingClientRect().top - answered.getBoundingClientRect().top : -1;
  const top = answered && above > 0 && above < innerHeight / 2 ? answered : card;
  // A phone's header lies over the page's top: stop below it.
  const bar = document.querySelector('.astryx-app-shell-header')?.getBoundingClientRect().bottom ?? 0;
  top.style.scrollMarginTop = `calc(${Math.max(0, bar)}px + var(--spacing-2))`;
  top.scrollIntoView({block: 'start'});
  card.focus({preventScroll: true, focusVisible: true} as FocusOptions);
  movedAt = Date.now();
}

/** An answer right after this is refused, as after any move of the focus. */
export const markMoved = () => void (movedAt = Date.now());

export type Actions = {
  choose: (item: Item, option: string) => void;
  send: (item: Item) => void;
  sendNote: (item: Item) => void;
  approve: (item: Item) => void;
  retry: (item: Item) => void;
};

/** Whether the card names more than one repository: its short links then say which (#1498). */
export const ManyRepos = createContext(false);

/** `namesManyRepos` over what a card says and the work it is about. */
export const manyReposOf = (ask: Ask, ...work: (string | null | undefined)[]) =>
  namesManyRepos([ask.question, ask.context, ...(ask.options ?? []), ask.recommendation, ...work]);

/** The links of a short question: as a heading it holds none. */
export function QuestionLinks({text}: {text: string}) {
  return linksIn(text, useContext(ManyRepos)).map(link => (
    <ExtLink key={link.url} href={link.url} tooltip={link.url}>
      {link.text}
    </ExtLink>
  ));
}

/** An asker's line: text, and a short link for each address or `owner/repo#n` in it. */
function Linked({children}: {children: string}) {
  const many = useContext(ManyRepos);
  return (
    <>
      {codeParts(children).map((words, at, all) =>
        at % 2 ? (
          <Code key={at}>{words}</Code>
        ) : (
          <Fragment key={at}>
            {linkify(words, many, all.length === 1).map((part, i) =>
              part.url ? (
                <ExtLink key={i} href={part.url} tooltip={part.url} type="inherit">
                  {part.text}
                </ExtLink>
              ) : (
                <Fragment key={i}>{part.text}</Fragment>
              ),
            )}
          </Fragment>
        ),
      )}
    </>
  );
}

/** A line of an asker's text; a list item's wrapped lines stand under its text, not its mark. */
function Line({text}: {text: string}) {
  const item = listItem(text);
  const line = (part: string) => (
    <Text display="block" wordBreak="break-word">
      <Linked>{part}</Linked>
    </Text>
  );
  if (!item) return line(text);
  return (
    <HStack gap={1.5}>
      <StackItem style={{flexShrink: 0}}>{line(item.mark)}</StackItem>
      <StackItem size="fill" style={{minWidth: 0}}>{line(item.text)}</StackItem>
    </HStack>
  );
}

function Paragraphs({of}: {of: string[][]}) {
  return (
    <>
      {of.map((lines, p) => (
        <VStack key={p} gap={0}>
          {lines.map((line, i) => (
            <Line key={i} text={line} />
          ))}
        </VStack>
      ))}
    </>
  );
}

export function Context({text, hasKey}: {text: string; hasKey?: boolean}) {
  const {words, commands} = splitCommands(text);
  const facts = paragraphs(words);
  return (
    <VStack gap={3}>
      {facts.length > 0 && (
        <VStack gap={2}>
          <Paragraphs of={facts} />
        </VStack>
      )}
      {commands.map((command, i) => (
        <CommandBlock key={`${i} ${command.command}`} of={command} hasKey={hasKey && i === 0} />
      ))}
    </VStack>
  );
}

/** A long question as text to read (#1415), with what it asks set apart. */
export function QuestionBody({text}: {text: string}) {
  const {body, asks} = layout(text);
  return (
    <VStack gap={3} style={{maxWidth: '70ch'}}>
      <Paragraphs of={body} />
      {asks && (
        <Text display="block" weight="bold" wordBreak="break-word">
          <Linked>{asks}</Linked>
        </Text>
      )}
    </VStack>
  );
}

/** Who gets the answer to a question whose asker is gone (#1415). */
export function GoneNote({gone, board}: {gone: NonNullable<Item['gone']>; board: Board}) {
  const {to, finished} = gone;
  const roles = board.state.roles ?? {};
  const who = to && `${roles[to]?.level === 'root-coordinator' ? 'The coordinator' : 'The lead'} ${short(to)}`;
  return (
    <Text type="supporting" color="secondary" display="block" wordBreak="break-word">
      {'The agent that asked is gone. '}
      {who ? `${who} gets your answer.` : 'No lead or coordinator is up: your answer waits for a coordinator.'}
      {finished && ' The task is finished.'}
    </Text>
  );
}

/** A picture as wide as the card, whole; a click opens it full size. Its box keeps its height while it loads. */
export function Shot({ask, name, token}: {ask: string; name: string; token: string}) {
  const {src, isFailed} = usePicture(ask, name, token);
  const [isOpen, setOpen] = useState(false);
  return (
    <VStack gap={1}>
      <ClickableCard label={`Open ${name} full size`} padding={0} variant="muted" onClick={() => src && setOpen(true)}>
        <AspectRatio ratio={16 / 10} fit="contain">
          {src ? <img src={src} alt={name} /> : <Skeleton width="100%" height="100%" />}
        </AspectRatio>
      </ClickableCard>
      <Text type="supporting" color="secondary" wordBreak="break-word">
        {isFailed ? `${name} did not load; retrying` : name}
      </Text>
      {src && <Lightbox isOpen={isOpen} onOpenChange={setOpen} media={{src, alt: name, caption: name}} hasZoom />}
    </VStack>
  );
}

/** A long name keeps its start and its end; the tooltip has all of it. */
export function Name({children}: {children: string}) {
  const cut = children.length > 20 ? children.length - 8 : children.length;
  const part = (text: string) => (
    <Text type="code" color="secondary" maxLines={1} hasTruncateTooltip={false}>{text}</Text>
  );
  if (cut === children.length) return part(children);
  return (
    <Tooltip content={children}>
      <HStack gap={0} style={{minWidth: 0}}>
        {part(children.slice(0, cut))}
        <StackItem>{part(children.slice(cut))}</StackItem>
      </HStack>
    </Tooltip>
  );
}

/** The state of the agent a card names, as Panes marks it. */
export function AskerMark({item, board}: {item: Item; board: Board}) {
  const agent = item.lead?.agent ?? item.ask.by;
  const state = (board.state.agents[agent] as {state?: string} | undefined)?.state ?? (item.gone ? 'down' : 'unknown');
  return <StateMark state={markOf(state)} label={state} />;
}

/** Who leads the work, how old the question is, and the work itself. */
function Who({item, board, heading, pane}: {item: Item; board: Board; heading: string; pane?: string | null}) {
  const {lead} = item;
  // With no lead named, the asker and the asker's task are what is known.
  const task = item.ask.task ? (board.state.tasks[item.ask.task] as {title?: string; url?: string | null} | undefined) : undefined;
  const work = lead ? lead.title : (task?.title ?? item.ask.task?.replace(/^task:/, ''));
  // A long question's heading says the title already.
  const title = work === heading ? undefined : work;
  const url = lead ? lead.url : task?.url;
  const link = url && webUrl(url) ? url : undefined;
  return (
    <VStack gap={0.5}>
      <HStack gap={1.5} vAlign="center" wrap="wrap">
        <HStack gap={1.5} vAlign="center" maxWidth="100%" style={{minWidth: 0}}>
          {lead && (
            <StackItem>
              <Text type="supporting" color="secondary">Lead</Text>
            </StackItem>
          )}
          <AskerMark item={item} board={board} />
          <Name>{short(lead?.agent ?? item.ask.by)}</Name>
          <StackItem>
            <Text type="supporting" color="secondary" hasTabularNumbers textWrap="nowrap">{`· ${age(Date.now() - Date.parse(item.ask.since))} ago`}</Text>
          </StackItem>
        </HStack>
        {item.blocks && !item.answer && <Token size="sm" color="red" label="Blocks work" />}
        <OpenPane to={pane ?? null} />
      </HStack>
      {(title || link) && (
        <Text type="supporting" color="secondary" wordBreak="break-word">
          {title}
          {link && (
            <>
              {title && ' · '}
              <ExtLink type="supporting" href={link} tooltip={link}>
                {lead?.reference ?? refLabel(link)}
              </ExtLink>
            </>
          )}
        </Text>
      )}
    </VStack>
  );
}

/**
 * A label's box from its capitals' middle outwards, so that the button centres what is seen: some
 * fonts put their letters high in the line. The trimmed box and its padding are as high as the lines
 * were, and the padding holds what goes below the baseline, which the button would cut off. A
 * browser that cannot trim keeps the plain lines.
 */
const CAPS_MIDDLE = CSS.supports('text-box', 'trim-both cap alphabetic') ? ({textBox: 'trim-both cap alphabetic', paddingBlock: 'calc((1lh - 1cap) / 2)'} as CSSProperties) : undefined;

type Choice = {item: Item; current?: string; onChoose: (option: string) => void; isDisabled: boolean; isFinger?: boolean};

/**
 * One small button for each option, each as wide as its words. For a finger the recommended one is
 * first and filled, and no key is shown; each keeps its number, so a digit key means the same.
 */
export function optionButtons({item, current, onChoose, isDisabled, isFinger}: Choice) {
  const options = item.ask.options ?? [];
  if (!options.length) return null;
  return <OptionButtons item={item} current={current} onChoose={onChoose} isDisabled={isDisabled} isFinger={isFinger} />;
}

function OptionButtons({item, current, onChoose, isDisabled, isFinger}: Choice) {
  const options = item.ask.options ?? [];
  const many = useContext(ManyRepos);
  const shown = (text: string) => shortText(deurl(text), many);
  const recommended = recommendedIndex(options, item.ask.recommendation);
  const at = currentIndex(options, current);
  const order = options.map((option, i) => ({option, i}));
  if (isFinger) order.sort((a, b) => Number(b.i === recommended) - Number(a.i === recommended));
  return order.map(({option, i}) => {
    const {label, detail} = optParts(option);
    const isRecommended = i === recommended;
    const words = [i === at && 'current', needsNote(option, item.ask) && 'write a note'].filter(Boolean);
    const marks = [isRecommended && 'recommended', ...words].filter(Boolean).join(' · ');
    return (
      <Button
        key={i}
        size="sm"
        isDisabled={isDisabled}
        variant={isFinger && i === recommended ? 'primary' : 'secondary'}
        label={[shown(label), marks, detail && shown(detail)].filter(Boolean).join(', ')}
        aria-keyshortcuts={isFinger || i > 8 ? undefined : String(i + 1)}
        style={{height: 'auto', minHeight: 'var(--size-element-sm)', minWidth: 'var(--size-element-sm)', maxWidth: '100%', paddingBlock: detail ? 'var(--spacing-2)' : 'var(--spacing-1)', borderRadius: 16, whiteSpace: 'normal', textAlign: 'start'}}
        onClick={() => onChoose(option)}>
        {/* By the baseline: the number stands on the first line of a long label. */}
        <HStack gap={1.5} style={{alignItems: 'baseline'}}>
          {!isFinger && (
            <span aria-hidden="true" style={{display: 'inline-flex', flexShrink: 0}}>
              <Caps keys={String(i + 1)} />
            </span>
          )}
          <VStack gap={0} style={{minWidth: 0}}>
            <Text display="block" color="inherit" wordBreak="break-word" style={detail ? undefined : CAPS_MIDDLE}>
              <Text color="inherit" weight="semibold">{shown(label)}</Text>
              {/* A star, which costs a finger's row less than the word; the button's name says it. */}
              {isRecommended && (
                <>
                  {isFinger ? '\u00a0' : ' · '}
                  <span style={{whiteSpace: 'nowrap'}}>
                    <Star size={14} fill="currentColor" aria-hidden="true" style={{display: 'inline-block', verticalAlign: '-2px'}} />
                    {!isFinger && '\u00a0recommended'}
                  </span>
                </>
              )}
              {words.map(word => ` · ${word}`).join('')}
            </Text>
            {detail && (
              <Text type="supporting" color="inherit" display="block" wordBreak="break-word">
                {shown(detail)}
              </Text>
            )}
          </VStack>
        </HStack>
      </Button>
    );
  });
}

/** Whether the options stand above the field however short they are. */
export const hasDetail = (item: Item) => !!item.ask.options?.some(option => optParts(option).detail);

/** What no button holds: the options' links, and a recommendation that is none of them. */
export function OptionNotes({item, isFinger}: {item: Item; isFinger?: boolean}) {
  const options = item.ask.options ?? [];
  const many = useContext(ManyRepos);
  const recommended = recommendedIndex(options, item.ask.recommendation);
  const links = options.flatMap((option, i) => urlsIn(option).map(url => ({url, number: i + 1})));
  const other = item.ask.recommendation && recommended < 0;
  if (!links.length && !other) return null;
  return (
    <VStack gap={2}>
      {links.map(({url, number}) => (
        <Text key={`${number} ${url}`} type="supporting" color="secondary" wordBreak="break-word">
          {`${isFinger ? shortText(deurl(optParts(options[number - 1]).label), many) : number}: `}
          <ExtLink type="supporting" href={url} tooltip={url}>
            {shortUrl(url, many)}
          </ExtLink>
        </Text>
      ))}
      {other && <Text type="supporting" color="secondary" wordBreak="break-word">{`Recommended: ${item.ask.recommendation}`}</Text>}
    </VStack>
  );
}

/** The options where no field stands under them: a Kanban card. */
export function Options(props: Choice) {
  return (
    <VStack gap={2}>
      <HStack gap={2} wrap="wrap">{optionButtons(props)}</HStack>
      <OptionNotes item={props.item} />
    </VStack>
  );
}

/** ⌘+Enter on a Mac, Ctrl+Enter elsewhere: sends what is typed. Enter alone stays a new line. */
const isSend = (event: KeyboardEvent) =>
  event.key === 'Enter' && (event.metaKey || event.ctrlKey) && !event.altKey && !event.shiftKey && !event.repeat && !event.nativeEvent.isComposing;

/** `send` on ⌘+Enter in a text field below. */
export const sendFromField = (send: () => void) => (event: KeyboardEvent) => {
  if (!isSend(event) || !(event.target as HTMLElement).matches('textarea')) return;
  event.preventDefault();
  send();
};

export function NoteBox({item, kept, actions}: {item: Item; kept: Kept; actions: Actions}) {
  const {note = ''} = kept;
  return (
    <VStack gap={2} onKeyDown={sendFromField(() => actions.sendNote(item))} data-keep-seen="">
      <VStack gap={0}>
        <Text weight="semibold">What should change?</Text>
        <Text type="supporting" color="secondary" wordBreak="break-word">{deurl(optParts(note).label)}</Text>
      </VStack>
      <Composer
        field={item.id}
        sendLabel="Send with this note"
        onSend={() => actions.sendNote(item)}
        text={{'aria-label': 'What should change?', rows: 3, onChange: event => setCard(item.id, {draft: event.target.value})}}
      />
      <HStack gap={2} wrap="wrap">
        <Button label="Back to the options" variant="ghost" onClick={() => setCard(item.id, {note: undefined})} />
      </HStack>
    </VStack>
  );
}

function Reply({item, current, kept, actions}: {item: Item; current?: string; kept: Kept; actions: Actions}) {
  const {isConfirming} = kept;
  const hasOptions = (item.ask.options?.length ?? 0) > 0;
  const label = hasOptions ? 'A note with your pick, or a free answer' : 'Reply';
  return (
    <VStack gap={2} onKeyDown={sendFromField(() => actions.send(item))}>
      <OptionNotes item={item} />
      <Composer
        field={item.id}
        onSend={() => actions.send(item)}
        choices={optionButtons({item, current, isDisabled: isUploading(kept.files), onChoose: option => actions.choose(item, option)})}
        isChoicesAbove={hasDetail(item)}
        text={{'aria-label': label, placeholder: label, rows: 2, onChange: event => setCard(item.id, {draft: event.target.value})}}
      />
      {!isConfirming && (
        <HStack hAlign="end">
          <Button label="Approve as written…" variant="ghost" tooltip="Signs off on the exact question text, not an option" onClick={() => setCard(item.id, {isConfirming: true})} />
        </HStack>
      )}
      {isConfirming && (
        <VStack gap={2}>
          <Text type="supporting" color="secondary" wordBreak="break-word">{`Approve exactly: “${item.ask.question}”`}</Text>
          <HStack gap={2} wrap="wrap">
            <Button label="Confirm approval" variant="primary" onClick={() => actions.approve(item)} />
            <Button label="Cancel" variant="ghost" onClick={() => setCard(item.id, {isConfirming: false})} />
          </HStack>
        </VStack>
      )}
    </VStack>
  );
}

/** Why the operator is asked, as a footnote (#1741). */
export function WhyYou({ask}: {ask: Item['ask']}) {
  return (
    <Text type="supporting" color="secondary" display="block" wordBreak="break-word">
      {whyYou(ask)}
    </Text>
  );
}

/** The tick saved with the answer (#1741): on until the operator takes it off. */
export function Tick({item, kept}: {item: Item; kept: Kept}) {
  if (!takesTick(item.ask)) return null;
  return (
    <CheckboxInput
      label="The asker should have answered this without me"
      value={tickOf(item, kept.avoidable)}
      onChange={avoidable => setCard(item.id, {avoidable})}
    />
  );
}

/** The time left to Undo, by the hub's clock. It shows the deadline; the hub acts on it. */
function TimeLeft({until, skew}: {until: string; skew: number}) {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), 250);
    return () => window.clearInterval(timer);
  }, []);
  const left = Math.ceil((Date.parse(until) - now - skew) / 1000);
  return <>{left > 0 ? ` Undo for ${left} s.` : ' Sending…'}</>;
}

/** What a folded card says about the answer on its way, and what can still be done about it. */
export function OnTheWay({item, mine, skew, answer, heading}: {
  item: Item;
  mine?: Answer;
  skew: number;
  answer: NonNullable<ReturnType<typeof folded>>;
  /** Left out when the question already stands above the line. */
  heading?: string;
}) {
  const {held, until} = answer;
  const isWithdrawing = mine?.phase === 'withdrawing';
  const chose = mine?.isOthers ? 'Answered first elsewhere:' : answer.approve ? 'You approved' : 'You chose';
  const status =
    mine?.phase === 'saving' ? `Saving “${plain(answer.answer)}”…`
    : mine?.phase === 'sent' ? `Sent “${plain(answer.answer)}”`
    : isWithdrawing ? `Taking back “${plain(answer.answer)}”…`
    : <>{chose} “{plain(answer.answer)}”.{until && <TimeLeft until={until} skew={skew} />}{mine?.error && ` Undo did not reach the hub: ${mine.error}`}</>;
  return (
    <Folded
      item={item}
      sent={answer.answer}
      dot="accent"
      status={status}
      heading={heading}
      action={held && !isWithdrawing && <Button label="Undo" size="sm" onClick={() => answers.undo(item.id, answer)} />}
    />
  );
}

/** What an Undo that lost the race says, in the Inbox and on a Kanban card. */
export const lateLine = (mine?: Answer) => (mine?.phase === 'late' ? `Undo came too late: “${plain(mine.answer)}” was already sent.` : null);

/** A card folded to one line: the heading, then what became of the answer. */
function Folded({item, sent, status, dot, action, heading}: {item: Item; sent: string; status: ReactNode; dot: 'accent' | 'success'; action?: ReactNode; heading?: string}) {
  // While something can still be done, a line below the view stays at its foot: the focus may have gone up.
  const stays = dot === 'accent' && action ? ({position: 'sticky', bottom: 'var(--spacing-3)', zIndex: 1} as const) : undefined;
  return (
    <Card padding={3} data-card={item.id} tabIndex={-1} style={stays}>
      <HStack gap={3} vAlign="center">
        <StatusDot variant={dot} label={dot === 'accent' ? 'Sending' : 'Answered'} isPulsing={dot === 'accent'} />
        <StackItem size="fill" style={{minWidth: 0}}>
          <VStack gap={0.5}>
            {heading && <Text display="block" wordBreak="break-word"><PlainWords text={heading} /></Text>}
            <SentFiles text={sent} />
            <Text type="supporting" color="secondary" hasTabularNumbers wordBreak="break-word">
              {status}
            </Text>
          </VStack>
        </StackItem>
        {action && <StackItem style={{flexShrink: 0}}>{action}</StackItem>}
      </HStack>
    </Card>
  );
}

/** The line of an answer the hub has sent: what it was, who took it, and Change. */
export function Answered({item, mine, heading, onChange}: {item: Item; mine?: Answer; heading?: string; onChange: () => void}) {
  const {ask, answer} = item;
  if (!answer) return null;
  const holder = short(item.holder ?? ask.by);
  return (
    <Folded
      item={item}
      sent={answer.answer}
      heading={heading}
      dot="success"
      status={`${lateLine(mine) ?? `${answer.approve ? 'Approved' : 'Answered'}: ${plain(answer.answer)}${/[.?!…]$/.test(plain(answer.answer)) ? '' : '.'}`} ${answer.acked ? `${holder} took it.` : `Waiting for ${holder} to take it.`}`}
      action={<Button label="Change" size="sm" variant="ghost" onClick={onChange} />}
    />
  );
}

/** A card's keys: a digit chooses, Enter goes to the field, ⌘/Ctrl+Enter sends. */
export const cardKeys = (item: Item, kept: Kept, actions: Actions, pane?: string | null) => {
  const {ask} = item;
  return (event: KeyboardEvent<HTMLDivElement>) => {
    const target = event.target as HTMLElement;
    // On the card itself; its fields send for themselves.
    if (isSend(event) && target === event.currentTarget) {
      event.preventDefault();
      if (kept.note === undefined) actions.send(item);
      else actions.sendNote(item);
      return;
    }
    // By the physical key: Alt types another character on a Mac.
    if (event.code === 'KeyO' && event.altKey && !event.ctrlKey && !event.metaKey && !event.shiftKey && !target.closest('input, textarea')) {
      if (!pane) return;
      event.preventDefault();
      location.hash = pane;
      return;
    }
    if (event.altKey || event.ctrlKey || event.metaKey || event.nativeEvent.isComposing || target.closest('input, textarea')) return;
    if (event.key === 'Enter' && target === event.currentTarget) {
      event.preventDefault();
      event.currentTarget.querySelector('textarea')?.focus();
      return;
    }
    if (named(event) === 'y' && !event.shiftKey) {
      const block = target.closest('[data-command]') ?? event.currentTarget.querySelector('[data-command]');
      const copy = block?.querySelector<HTMLButtonElement>('button');
      if (!copy) return;
      event.preventDefault();
      if (!event.repeat) copy.click();
      return;
    }
    const option = kept.note === undefined ? ask.options?.[Number(event.key) - 1] : undefined;
    if (option === undefined || settling(Date.now(), movedAt, event.repeat)) return;
    event.preventDefault();
    actions.choose(item, option);
  };
};

export function AskCard({item, board, token, skew, kept, mine, isMarked, actions, isPhone, pane}: {
  item: Item;
  board: Board;
  token: string;
  skew: number;
  kept: Kept;
  mine?: Answer;
  isMarked: boolean;
  actions: Actions;
  /** Answer controls a finger can hit, as on the phone's question screen. */
  isPhone?: boolean;
  /** Where its asker's pane is; the card inside Panes is given none. */
  pane?: string | null;
}) {
  const {id, ask, answer} = item;
  const task = ask.task ? (board.state.tasks[ask.task] as {url?: string | null} | undefined) : undefined;
  const many = manyReposOf(ask, item.lead?.url, item.lead?.reference, task?.url);
  const heading = headingOf(id, ask, board.state.tasks, many);
  const going = folded(item, mine);
  if (going) return <OnTheWay item={item} mine={mine} skew={skew} answer={going} heading={heading} />;
  const late = lateLine(mine);
  // A change that was not saved opens the card again, to say so.
  if (answer && !kept.isChanging && mine?.phase !== 'failed') {
    return <Answered item={item} mine={mine} heading={heading} onChange={() => setCard(id, {isChanging: true})} />;
  }

  const shots = board.images?.[id] ?? [];
  return (
    <ManyRepos value={many}>
      <Card data-card={id} data-open="" tabIndex={-1} padding={5} elevation={isMarked ? 'med' : 'none'} onKeyDown={cardKeys(item, kept, actions, pane)}>
        <VStack gap={4}>
          <VStack gap={2}>
            <Heading level={2}>
              <Link href={`#inbox/${encodeURIComponent(id)}`} type="inherit" weight="semibold" color="primary">
                <PlainWords text={heading} />
              </Link>
            </Heading>
            <Who item={item} board={board} heading={heading} pane={pane} />
          </VStack>
          {late && <Text wordBreak="break-word">{late}</Text>}
          {mine?.phase === 'failed' && <FailedPress item={item} mine={mine} actions={actions} />}
          {isShort(ask.question) ? <QuestionLinks text={ask.question} /> : <QuestionBody text={ask.question} />}
          {ask.context && <Context text={ask.context} hasKey />}
          {shots.length > 0 && (
            <VStack gap={3}>
              {shots.map(name => (
                <Shot key={name} ask={id} name={name} token={token} />
              ))}
            </VStack>
          )}
          {answer && (
            <HStack gap={2} vAlign="center" wrap="wrap">
              <Text type="supporting" color="secondary">Changing your answer: the asker gets a new tell saying it replaces the last one.</Text>
              <Button label="Keep it" size="sm" variant="ghost" onClick={() => setCard(id, {isChanging: false, note: undefined})} />
            </HStack>
          )}
          {!isPhone && <Tick item={item} kept={kept} />}
          {isPhone ? (
            <AnswerCard item={item} kept={kept} actions={actions} />
          ) : kept.note === undefined ? (
            <Reply item={item} current={answer?.answer} kept={kept} actions={actions} />
          ) : (
            <NoteBox item={item} kept={kept} actions={actions} />
          )}
          {item.gone && !answer && <GoneNote gone={item.gone} board={board} />}
          <WhyYou ask={ask} />
        </VStack>
      </Card>
    </ManyRepos>
  );
}

/** A press the hub did not take: the choice is kept, to send again or drop. */
export function FailedPress({item, mine, actions}: {item: Item; mine: Answer; actions: Actions}) {
  return (
    <Banner
      status="error"
      title={`Not saved: ${mine.error}`}
      description={
        <>
          <SentFiles text={mine.answer} />
          {`Your choice is kept: “${plain(mine.answer)}”`}
        </>
      }
      endContent={
        <HStack gap={2} wrap="wrap">
          <Button label="Try again" variant="primary" onClick={() => actions.retry(item)} />
          <Button label="Discard" variant="ghost" onClick={() => answers.discard(item.id)} />
        </HStack>
      }
    />
  );
}

/** What a press does, in the Inbox and on a Kanban card. `onPressed` runs once the card folds. */
export function useActions(onPressed?: (ask: string) => void): Actions {
  // The card folds at once; the hub saves the answer and holds it for Undo (#1269).
  const press = (item: Item, answer: string, approve: boolean, replaces = cardOf(item.id).isChanging ? item.answer?.answer : undefined, id = pressId(),
    avoidable = takesTick(item.ask) ? tickOf(item, cardOf(item.id).avoidable) : undefined) => {
    if (!answers.press({ask: item.id, press: id, answer, approve, replaces, avoidable})) return;
    // The card folds and what is below moves under the pointer: the second click of a double one must not answer it.
    movedAt = Date.now();
    setCard(item.id, {isConfirming: false, isChanging: false, note: undefined});
    onPressed?.(item.id);
  };
  const unsettled = () => !settling(Date.now(), movedAt, false);
  const said = (item: Item) => draftOf(item.id);
  // A press with a file still on its way sends nothing.
  const ready = (item: Item) => !isUploading(cardOf(item.id).files);
  return {
    choose(item, option) {
      if (!unsettled() || !ready(item)) return;
      const note = said(item);
      // An option that needs a note and has none opens the field instead of sending (#1239).
      if (needsNote(option, item.ask) && !note) {
        const host = document.activeElement?.closest('[data-card], .astryx-card');
        setCard(item.id, {note: option, isConfirming: false});
        requestAnimationFrame(() => (cardElement(item.id) ?? host)?.querySelector('textarea')?.focus({preventScroll: true}));
        return;
      }
      press(item, note ? `${option} — ${note}` : option, false);
    },
    send(item) {
      if (unsettled() && ready(item) && said(item)) press(item, said(item), false);
    },
    sendNote(item) {
      const {note} = cardOf(item.id);
      if (unsettled() && ready(item) && note !== undefined && said(item)) press(item, `${note} — ${said(item)}`, false);
    },
    approve(item) {
      if (unsettled() && ready(item)) press(item, said(item) || 'approved', true);
    },
    retry(item) {
      const failed = answers.get()[item.id];
      if (failed) press(item, failed.answer, failed.approve, failed.replaces, failed.press, failed.avoidable);
    },
  };
}

/** Keeps the first open card in view where it is when a refresh adds, folds or moves one above it. */
function useAnchor() {
  const anchor = useRef<{id: string; top: number} | null>(null);
  // An open card first: an answered one moves to "Answered", and the page must not follow it.
  const visible = cardElements().filter(card => card.getBoundingClientRect().bottom > 0 && card.getBoundingClientRect().top < innerHeight);
  const first = visible.find(card => card.dataset.open !== undefined) ?? visible[0];
  anchor.current = first ? {id: first.dataset.card!, top: first.getBoundingClientRect().top} : null;
  useLayoutEffect(() => {
    const was = anchor.current;
    const card = was && cardElement(was.id);
    if (!was || !card) return;
    let scroller = card.parentElement;
    while (scroller && !/(auto|scroll)/.test(getComputedStyle(scroller).overflowY)) scroller = scroller.parentElement;
    const moved = card.getBoundingClientRect().top - was.top;
    if (moved) (scroller ?? document.scrollingElement)!.scrollTop += moved;
  });
}

/** What the hub's board says settles the presses and drops the state of cards it no longer lists. */
export function useBoardTruth(board: Board, askedAt: number) {
  const mine = useAnswers();
  useEffect(() => {
    const all = board.inbox ?? [];
    answers.seen(all, askedAt);
    prune(all);
    keepPictures(board.images ?? {});
  }, [board, mine, askedAt]);
}

/** Esc closes a note field, and a held key presses no button, wherever cards are shown. */
export function useCardGuards() {
  useEffect(() => {
    // Esc closes a note field wherever the focus is, when which one is plain.
    const onEscape = (event: globalThis.KeyboardEvent) => {
      if (event.key !== 'Escape') return;
      const open = cardElements().map(card => card.dataset.card!).filter(ask => cardOf(ask).note !== undefined);
      const here = document.activeElement?.closest<HTMLElement>('[data-card]')?.dataset.card;
      const ask = here && open.includes(here) ? here : open.length === 1 ? open[0] : undefined;
      if (ask) setCard(ask, {note: undefined});
    };
    // A held key's repeats never press a button on a card (#1254).
    const onRepeat = (event: globalThis.KeyboardEvent) => {
      if (event.repeat && (event.key === 'Enter' || event.key === ' ') && (event.target as HTMLElement).closest('[data-card] button')) event.preventDefault();
    };
    document.addEventListener('keydown', onEscape);
    document.addEventListener('keydown', onRepeat, true);
    return () => {
      document.removeEventListener('keydown', onEscape);
      document.removeEventListener('keydown', onRepeat, true);
    };
  }, []);
}

type TabProps = {board: Board; token: string; skew: number; askedAt: number; address: {card: string | null}};

/** A phone has a list, and each question a screen of its own (#1504); the frame draws that one. */
export function InboxTab(props: TabProps) {
  return useAppShellMobile().isMobile ? <PhoneList {...props} /> : <Cards {...props} />;
}

function Cards({board, token, skew, askedAt, address}: TabProps) {
  const all = useMemo(() => board.inbox ?? [], [board]);
  const kept = useKept();
  const mine = useAnswers();
  useAnchor();
  const paneOf = usePanes(token, all.length > 0);

  useBoardTruth(board, askedAt);

  // #inbox/<ask id>: that card, once per visit of its address. An unknown id is just the Inbox.
  const [marked, setMarked] = useState<string | null>(null);
  useEffect(() => {
    const card = address.card ? cardElement(address.card) : undefined;
    setMarked(card?.dataset.open === undefined ? null : address.card);
    if (card?.dataset.open !== undefined) moveTo(card);
  }, [address]);

  // After an answer the focus goes to the next open card, once.
  const [from, setFrom] = useState<string | null>(null);
  useLayoutEffect(() => {
    if (from === null) return;
    setFrom(null);
    const next = pickNext(cardElements().map(card => ({id: card.dataset.card!, open: card.dataset.open !== undefined})), from);
    const card = next === null ? undefined : cardElement(next);
    if (card) moveTo(card, cardElement(from));
  }, [from]);

  const actions = useActions(setFrom);

  useCardGuards();

  const {live, sent} = inboxItems(all, kept.filter, Date.now() + skew, id => mine[id] !== undefined || kept.cards[id]?.isChanging === true);
  const {now, later, gone} = inboxOrder(live);
  // With nothing in it the prompt is the page; a hub without the prompt has the empty state.
  const isEmpty = !!board.given && isEmptyInbox(all, Date.now() + skew, id => mine[id] !== undefined || kept.cards[id]?.isChanging === true);
  const waiting = live.filter(i => !folded(i, mine[i.id])).length;
  // A card is long: a few now, the rest after the paint. A link to one has them all at once.
  let left = useGrowing(live.length + sent.length, 4, address.card !== null);
  const take = (items: Item[]) => {
    const part = items.slice(0, left);
    left -= part.length;
    return part;
  };
  const cards = (items: Item[]) =>
    items.map(item => (
      <AskCard key={item.id} item={item} board={board} token={token} skew={skew} kept={kept.cards[item.id] ?? {}} mine={mine[item.id]} isMarked={marked === item.id} actions={actions} pane={paneOf(item.lead?.agent ?? item.ask.by)} />
    ));
  const section = (title: string, items: Item[]) =>
    items.length > 0 && (
      <>
        <Heading level={4} accessibilityLevel={2} color="secondary">{title}</Heading>
        {cards(items)}
      </>
    );

  return (
    <VStack gap={6}>
      <HStack gap={3} vAlign="start" wrap="wrap">
        <StackItem size="fill" style={{flexBasis: 0, minWidth: 180}}>
          <VStack gap={1}>
            <Heading level={1}>Inbox</Heading>
            {!isEmpty && (
              <Text color="secondary">
                {waiting === 1 ? '1 question waits' : `${waiting} questions wait`}, blockers first.
              </Text>
            )}
          </VStack>
        </StackItem>
        {!isEmpty && <Filter value={kept.filter} onChange={setFilter} />}
        <TitleStart />
      </HStack>
      {/* One element, empty or not, so a question that arrives takes nothing from under the person typing. */}
      {board.given && (
        <div style={{width: '100%', maxWidth: isEmpty ? 680 : 'none', marginInline: 'auto', marginTop: isEmpty ? '16vh' : 0}}>
          <GiveTask given={board.given} skew={skew} isPrompt={isEmpty} isAboveSteps={firstSteps(board, isEmpty).length > 0} />
        </div>
      )}
      <FirstSteps board={board} hasField={isEmpty} />
      {isEmpty ? (
        <Text type="supporting" color="secondary" display="block" justify="center">
          No questions for you right now.
        </Text>
      ) : !live.length && !sent.length ? (
        kept.filter.trim() ? (
          <EmptyState headingLevel={2} title="Nothing matches the filter" />
        ) : (
          <EmptyState headingLevel={2} title="Nothing is waiting for you" description="Questions from agents and the root coordinator (agent-fleet ask) show up here." />
        )
      ) : (
        <VStack gap={4}>
          {live.length > 0 && waiting === 0 && <Text color="secondary">Nothing else is waiting for you.</Text>}
          {cards(take(now))}
          {section('Not urgent', take(later))}
          {section('Answered', take(sent))}
          {section('The agent that asked is gone', take(gone))}
        </VStack>
      )}
    </VStack>
  );
}
