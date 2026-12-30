import {isAnsweredAlready} from '../answers.ts';
import {FleetAlarm} from '../Alerts.tsx';
import {Divider} from '@astryxdesign/core/Divider';
import {createContext, Fragment, useContext, useEffect, useMemo, useLayoutEffect, useRef, useState, type ComponentProps, type KeyboardEvent, type ReactNode} from 'react';
import {ChatAnswered} from '../FromChats.tsx';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Banner} from '@astryxdesign/core/Banner';
import {Button} from '@astryxdesign/core/Button';
import {AspectRatio} from '@astryxdesign/core/AspectRatio';
import {Card} from '@astryxdesign/core/Card';
import {Code} from '@astryxdesign/core/CodeBlock';
import {ClickableCard} from '@astryxdesign/core/ClickableCard';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {Icon} from '@astryxdesign/core/Icon';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {List, ListItem} from '@astryxdesign/core/List';
import {Skeleton} from '@astryxdesign/core/Skeleton';
import {StatusDot} from '@astryxdesign/core/StatusDot';
import {Heading, Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import {Tooltip} from '@astryxdesign/core/Tooltip';
import {VisuallyHidden} from '@astryxdesign/core/VisuallyHidden';
import {PencilLine} from 'lucide-react';
import {AnswerCard} from '../AnswerCard.tsx';
import {Composer, SentFiles} from '../Attach.tsx';
import {composed, isUploading, plain} from '../attach.ts';
import {folded, pressId, type Answer} from '../answers.ts';
import {hasHosts, type Board} from '../board.ts';
import {formatted} from '../command.ts';
import {CommandBlock} from '../CommandBlock.tsx';
import {ExtLink} from '../ExtLink.tsx';
import {GiveTask, SentTasks} from '../GiveTask.tsx';
import {
  APPROVE_MERGE, approvesNothing, mergeName, NOT_YET, wordsWith, currentIndex, deurl, headingOf, inboxItems, inboxOrder, isEmptyInbox, isShort, layout, linkify, linksIn, listItem, namesManyRepos, needsNote, optParts, paragraphs, pickNext, recommendedIndex, asPressed, isSentBack, refLabel, SENT_BACK, SENT_BACK_FOR, settling, shortText, shortUrl, urlsIn, webUrl, whyYou,
  type Ask, type Item, type Merge,
} from '../inbox.ts';
import {answers, draftOf, cardOf, prune, setCard, setFilter, useAnswers, useKept, type Card as Kept, retakeAsk} from '../inboxStore.ts';
import {codeParts} from '../findings.ts';
import {named} from '../keys.ts';
import {keepPictures, usePicture} from '../pictures.ts';
import {usePanes} from '../OpenPane.tsx';
import {PlainWords} from '../PlainWords.tsx';
import {markOf, StateMark} from '../StateMark.tsx';
import {FirstSteps} from '../FirstSteps.tsx';
import {firstSteps} from '../firstSteps.ts';
import {PhoneList} from '../PhoneInbox.tsx';
import {useGrowing} from '../useGrowing.ts';
import {Filter} from '../Filter.tsx';
import {TitleStart} from '../StartNew.tsx';
import {Caps} from '../KeyHint.tsx';
import {Picture, useInboxGoals} from '../Late.tsx';
import {goalAddress, rulesAddress, spelled} from '../goalsView.ts';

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
  /** The one press that approves (#2898): a merge, on a card the hub marks. */
  approve: (item: Item) => void;
  notYet: (item: Item) => void;
  sendBack: (item: Item) => void;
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

/**
 * A card's context, each command to copy under the line that introduced it; the question's, which
 * keeps its words, above them all.
 */
export function Context({text, question, hasKey}: {text?: string | null; question: string; hasKey?: boolean}) {
  const own = formatted(text ?? '');
  const asked = formatted(question, true).commands.filter(a => !own.commands.some(c => c.command === a.command));
  const parts = [{words: '', commands: asked}, ...own.parts].map(part => ({facts: paragraphs(part.words), commands: part.commands})).filter(part => part.facts.length || part.commands.length);
  if (!parts.length) return null;
  const first = parts.find(part => part.commands.length)?.commands[0];
  return (
    <VStack gap={3}>
      {parts.map((part, p) => (
        <Fragment key={p}>
          {part.facts.length > 0 && (
            <VStack gap={2}>
              <Paragraphs of={part.facts} />
            </VStack>
          )}
          {part.commands.map((command, i) => (
            <CommandBlock key={`${i} ${command.command}`} of={command} hasKey={hasKey && command === first} />
          ))}
        </Fragment>
      ))}
    </VStack>
  );
}

/** A long question as text to read (#1415), with what it asks set apart. */
export function QuestionBody({text}: {text: string}) {
  const {body, asks} = layout(formatted(text, true).words);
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
      {src && <Picture isOpen={isOpen} onOpenChange={setOpen} media={{src, alt: name, caption: name}} hasZoom />}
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

export const Blocks = ({item}: {item: Item}) => item.blocks && !item.answer && <Token size="sm" color="orange" label="Blocks work" />;

/** Who asks, who leads the work, how old the question is, and the work itself. */
function Who({item, board, heading, paneOf}: {item: Item; board: Board; heading: string; paneOf?: (agent: string) => string | null}) {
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
          <AskerMark item={item} board={board} />
          <AgentLink agent={item.ask.by} paneOf={paneOf} />
          <StackItem>
            <Text type="supporting" color="secondary" hasTabularNumbers textWrap="nowrap">{`asks you, ${spelled(item.ask.since, Date.now())} ago`}</Text>
          </StackItem>
        </HStack>
        {lead && lead.agent !== item.ask.by && (
          <HStack gap={1.5} vAlign="center">
            <Text type="supporting" color="secondary">Lead</Text>
            <AgentLink agent={lead.agent} paneOf={paneOf} />
          </HStack>
        )}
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
 * A question's options as a list above the field (#1991): the key in front, the detail under the
 * label, the marks at the end. A phone has no key and rows a finger high.
 */
export function Options({item, current, onChoose, isDisabled}: {item: Item; current?: string; onChoose: (option: string) => void; isDisabled: boolean}) {
  const options = item.ask.options ?? [];
  const many = useContext(ManyRepos);
  const {isMobile} = useAppShellMobile();
  const shown = (text: string) => shortText(deurl(text), many);
  const recommended = recommendedIndex(options, item.ask.recommendation);
  const at = currentIndex(options, current);
  const links = options.flatMap((option, i) => urlsIn(option).map(url => ({url, name: isMobile ? shown(optParts(option).label) : String(i + 1)})));
  return (
    <VStack gap={2}>
      {options.length > 0 && (
        <List density="compact" edge="flush" style={{display: 'flex', flexDirection: 'column', gap: 'var(--spacing-2)'}}>
          {options.map((option, i) => {
            const {label, detail} = optParts(option);
            const isNote = needsNote(option, item.ask);
            // The button's name has them too: its row's end is outside it.
            const said = [i === recommended && 'recommended', i === at && 'current', isNote && 'write a note'].filter(Boolean);
            const marks = [
              i === recommended && <Token key="rec" size="sm" color="green" label="Recommended" />,
              i === at && <Token key="current" size="sm" color="blue" label="current" />,
              isNote && <Token key="note" size="sm" label="Write a note" icon={<Icon icon={PencilLine} size="xsm" />} />,
            ].filter(Boolean);
            return (
              <ListItem
                key={i}
                align="first-line"
                isDisabled={isDisabled}
                onClick={() => onChoose(option)}
                style={{border: 'var(--border-width) solid var(--color-border-emphasized)', paddingInline: 'var(--spacing-3)', ...(isMobile && {minHeight: 56, alignItems: detail ? undefined : 'center'})}}
                startContent={
                  isMobile ? undefined : (
                    <Caps keys={String(i + 1)} />
                  )
                }
                label={
                  <>
                    <Text display="block" weight="semibold" textWrap="wrap" wordBreak="break-word">{shown(label)}</Text>
                    {said.length > 0 && <VisuallyHidden>{`, ${said.join(', ')}`}</VisuallyHidden>}
                  </>
                }
                description={detail ? <Text type="supporting" color="secondary" display="block" wordBreak="break-word"><PlainWords text={shown(detail)} /></Text> : undefined}
                endContent={marks.length ? <VStack gap={1} hAlign="end" aria-hidden="true">{marks}</VStack> : undefined}
              />
            );
          })}
        </List>
      )}
      {links.map(({url, name}) => (
        <Text key={`${name} ${url}`} type="supporting" color="secondary" wordBreak="break-word">
          {`${name}: `}
          <ExtLink type="supporting" href={url} tooltip={url}>
            {shortUrl(url, many)}
          </ExtLink>
        </Text>
      ))}
      {item.ask.recommendation && recommended < 0 && (
        <Text type="supporting" color="secondary" wordBreak="break-word">{`Recommended: ${item.ask.recommendation}`}</Text>
      )}
    </VStack>
  );
}

/** The options of a card that asks for a merge, as text under its context (#2898): no word of an
 *  option says that it is a yes. */
export function AskerListed({item: {merge, ask}}: {item: Item}) {
  const options = ask.options ?? [];
  if (!merge || !options.length) return null;
  const recommended = recommendedIndex(options, ask.recommendation);
  return (
    <VStack gap={0.5}>
      <Text type="supporting" color="secondary" display="block">The asker listed:</Text>
      {options.map((option, i) => (
        <Line key={i} text={`- ${option}${i === recommended ? ' (recommended)' : ''}`} />
      ))}
    </VStack>
  );
}

/** The two answers of a card that asks for a merge (#2898), in place of its options. */
export function MergeChoice({item, kept, actions}: {item: Item; kept: Kept; actions: Actions}) {
  const {isMobile} = useAppShellMobile();
  const {merge} = item;
  if (!merge) return null;
  const size = isMobile ? 'lg' : 'md';
  const isDisabled = isUploading(kept.files);
  return (
    <VStack gap={3}>
      <HStack gap={3} vAlign="center" wrap="wrap">
        <Button label={APPROVE_MERGE} variant="primary" size={size} isDisabled={isDisabled} onClick={() => actions.approve(item)} />
        <span title={merge.head}>
          <Text wordBreak="break-word">{mergeName(merge)}</Text>
        </span>
      </HStack>
      <HStack>
        <Button label={`${NOT_YET}…`} variant="secondary" size={size} isDisabled={isDisabled} onClick={() => actions.notYet(item)} />
      </HStack>
    </VStack>
  );
}

/** What the person said to a merge, once it is said. */
export function mergeAnswered(merge: Merge, {answer, approve}: {answer: string; approve?: boolean}) {
  const quoted = (words: string) => `“${words}”${/[.?!…]$/.test(words) ? '' : '.'}`;
  if (!approve) return `The merge is not approved. You answered: ${quoted(plain(answer))}`;
  const words = plain(wordsWith(answer));
  return `You approved the merge of ${mergeName(merge)}.${words && ` With your words: ${quoted(words)}`}`;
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
        <Text type="supporting" color="secondary" wordBreak="break-word"><PlainWords text={deurl(optParts(note).label)} /></Text>
      </VStack>
      <Composer
        field={item.id}
        sendLabel="Send with this note"
        onSend={() => actions.sendNote(item)}
        text={{'aria-label': 'What should change?', rows: 3, onChange: event => setCard(item.id, {draft: event.target.value})}}
      />
      <HStack gap={3} wrap="wrap" vAlign="center">
        <Button label={item.merge ? 'Back' : 'Back to the options'} variant="ghost" onClick={() => setCard(item.id, {note: undefined})} />
        <NotSent item={item} kept={kept} />
      </HStack>
      <SendBack item={item} kept={kept} actions={actions} />
    </VStack>
  );
}

/** The words over the options. */
export const PressOne = ({item, kept}: {item: Item; kept: Kept}) =>
  item.merge ? null : approvesNothing(item) ? (
    <Text type="supporting" color="secondary" display="block">This card does not name one pull request and its one full head, so an answer here approves no merge.</Text>
  ) :
  (item.ask.options?.length ?? 0) > 0 && !!kept.draft && <Text type="supporting" color="secondary" display="block">Your words below go with your choice:</Text>;

/** One's own words under the options, and the press that sends them. */
export function Reply({item, kept, actions, text}: {item: Item; kept: Kept; actions: Actions; text?: ComponentProps<'textarea'>}) {
  const {isMobile} = useAppShellMobile();
  const {draft = '', files = []} = kept;
  const label = item.merge ? 'Your words, sent with either answer' : (item.ask.options?.length ?? 0) > 0 ? 'Or answer in your own words' : 'Your answer';
  // With a phone's keyboard up the field and its press are kept in sight together (#1659).
  return (
    <VStack gap={2} onKeyDown={sendFromField(() => actions.send(item))} data-keep-seen="">
      {/* The field has the same words as its name. */}
      <Text type="supporting" color="secondary" display="block" aria-hidden="true">{label}</Text>
      <Composer field={item.id} hasNoSend onSend={() => actions.send(item)} text={{'aria-label': label, rows: 2, ...text, onChange: event => setCard(item.id, {draft: event.target.value})}} />
      {/* A phone's long answer scrolls in the footer: the press stays at its foot. */}
      {item.merge ? (
        !!composed(draft, files) && <Text type="supporting" color="secondary" display="block">An approval counts at once: the merge does not wait for your words.</Text>
      ) : <HStack gap={3} vAlign="center" wrap="wrap" style={isMobile ? {position: 'sticky', bottom: 0, zIndex: 1, background: 'var(--color-background-surface)'} : undefined}>
        <Button label="Send my words" variant="secondary" size={isMobile ? 'lg' : 'md'} isDisabled={!composed(draft, files) || isUploading(files)} onClick={() => actions.send(item)} />
        <NotSent item={item} kept={kept} />
      </HStack>}
      <SendBack item={item} kept={kept} actions={actions} />
    </VStack>
  );
}

/** Why the operator is asked, as a footnote (#1741); the rule leads to the project's Rules. */
export function WhyYou({item}: {item: Item}) {
  const said = whyYou(item.ask);
  if (!said) return null;
  const rule = said.rule?.replace(/[.\s]+$/, '');
  return (
    <Text type="supporting" color="secondary" display="block" wordBreak="break-word">
      {'Why you: '}
      {rule && (item.rules ? <Link href={rulesAddress(item.rules)} type="supporting" hasUnderline>{rule}</Link> : rule)}
      {rule && said.why && '. '}
      {said.why}
    </Text>
  );
}

/** In place of an answer: the card goes back to who decides (#2881). Words typed go with it. */
export function SendBack({item, kept, actions}: {item: Item; kept: Kept; actions: Actions}) {
  const {isMobile} = useAppShellMobile();
  if (!item.send_back) return null;
  return (
    <VStack gap={2} hAlign="start">
      <Divider />
      <Button label={`Send it back: ${short(item.send_back)} decides`} variant="secondary" size={isMobile ? 'lg' : 'md'} isDisabled={isUploading(kept.files)} onClick={() => actions.sendBack(item)} />
    </VStack>
  );
}

/** While there are words or a file in the field of a card with no answer (#2881). */
const NotSent = ({item, kept}: {item: Item; kept: Kept}) =>
  !item.answer && !item.pending && !!composed(kept.draft ?? '', kept.files ?? []) && <Text type="supporting" color="secondary">Not sent yet</Text>;

/** A card sent back, in a line. */
const sentBackSays = (item: Item) => `Sent back. ${item.send_back ? short(item.send_back) : 'The lead'} decides.`;

/** An agent's name, the way to its pane where it has one. */
export function AgentLink({agent, paneOf}: {agent: string; paneOf?: (agent: string) => string | null}) {
  const {isMobile} = useAppShellMobile();
  const to = paneOf?.(agent);
  const name = <Name>{short(agent)}</Name>;
  return to ? <Link href={to} type="inherit" hasUnderline style={isMobile ? {display: 'inline-flex', alignItems: 'center', minHeight: 44} : undefined}>{name}</Link> : name;
}

/** "For: <goal>", the way to it. */
export function ForGoal({item}: {item: Item}) {
  const {isMobile} = useAppShellMobile();
  if (!item.goal) return null;
  return (
    <Text type="supporting" color="secondary" display="block" wordBreak="break-word">
      {'For: '}
      <Link href={goalAddress(item.goal.id)} type="supporting" hasUnderline style={isMobile ? {display: 'inline-flex', alignItems: 'center', minHeight: 44} : undefined}>{item.goal.text}</Link>
    </Text>
  );
}

/** The time left to Undo, by the hub's clock. It shows the deadline; the hub acts on it. */
export function TimeLeft({until, skew}: {until: string; skew: number}) {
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
  const chose = mine?.isOthers ? (answer.approve ? 'Approved first elsewhere:' : 'Answered first elsewhere:') : answer.approve ? 'You approved' : 'You chose';
  const status =
    isSentBack(answer) && !isWithdrawing && !mine?.isOthers && !mine?.error ? <>{sentBackSays(item)}{until && <TimeLeft until={until} skew={skew} />}</>
    : mine?.phase === 'saving' ? `Saving “${plain(asPressed(answer))}”…`
    : mine?.phase === 'sent' ? `Sent “${plain(asPressed(answer))}”`
    : isWithdrawing ? `Taking back “${plain(asPressed(answer))}”…`
    : <>{item.merge && !mine?.isOthers ? mergeAnswered(item.merge, answer) : <>{chose} “{plain(asPressed(answer))}”.</>}{until && <TimeLeft until={until} skew={skew} />}{mine?.error && ` Undo did not reach the hub: ${mine.error}`}</>;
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
      // A question between agents: the one it waited on hears it too.
      status={`${lateLine(mine) ?? (isSentBack(answer) ? (answer.answer.startsWith(SENT_BACK_FOR) ? `${answer.answer}.` : sentBackSays(item)) : item.merge ? mergeAnswered(item.merge, answer) : `${ask.addressee ? 'You answered' : answer.approve ? 'Approved' : 'Answered'}: ${plain(answer.answer)}${/[.?!…]$/.test(plain(answer.answer)) ? '' : '.'}`)} ${answer.acked ? `${holder} took it.` : `Waiting for ${holder} to take it.`}${ask.addressee && short(ask.addressee) !== holder ? ` ${short(ask.addressee)} was told.` : ''}`}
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
    const option = kept.note === undefined && !item.merge ? ask.options?.[Number(event.key) - 1] : undefined;
    if (option === undefined || settling(Date.now(), movedAt, event.repeat)) return;
    event.preventDefault();
    actions.choose(item, option);
  };
};

export function AskCard({item, board, token, skew, kept, mine, isMarked, actions, isPhone, paneOf}: {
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
  /** Where an agent's pane is; the card inside Panes is given none. */
  paneOf?: (agent: string) => string | null;
}) {
  const {id, ask, answer} = item;
  const pane = paneOf?.(item.lead?.agent ?? ask.by);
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
            <HStack gap={2} vAlign="start" hAlign="between" wrap="wrap">
              <Heading level={2}>
                <Link href={`#inbox/${encodeURIComponent(id)}`} type="inherit" weight="semibold" color="primary">
                  <PlainWords text={heading} />
                </Link>
              </Heading>
              <Blocks item={item} />
            </HStack>
            <Who item={item} board={board} heading={heading} paneOf={paneOf} />
            <ForGoal item={item} />
          </VStack>
          {late && <Text wordBreak="break-word">{late}</Text>}
          {isPhone && mine?.phase === 'failed' && <FailedPress item={item} mine={mine} actions={actions} />}
          {isShort(ask.question) ? <QuestionLinks text={ask.question} /> : <QuestionBody text={ask.question} />}
          <Context text={ask.context} question={ask.question} hasKey />
          <AskerListed item={item} />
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
          {isPhone ? (
            <AnswerCard item={item} kept={kept} actions={actions} />
          ) : kept.note === undefined ? (
            <VStack gap={2}>
              <PressOne item={item} kept={kept} />
              {item.merge ? <MergeChoice item={item} kept={kept} actions={actions} /> : <Options item={item} current={answer?.answer} isDisabled={isUploading(kept.files)} onChoose={option => actions.choose(item, option)} />}
              <Reply item={item} kept={kept} actions={actions} />
            </VStack>
          ) : (
            <NoteBox item={item} kept={kept} actions={actions} />
          )}
          {/* Where the press was, on a computer: a tall card's top is out of sight. */}
          {!isPhone && mine?.phase === 'failed' && <FailedPress item={item} mine={mine} actions={actions} />}
          {item.gone && !answer && <GoneNote gone={item.gone} board={board} />}
          <WhyYou item={item} />
        </VStack>
      </Card>
    </ManyRepos>
  );
}

/** A press the hub did not take: the choice is kept, to send again or drop. */
export function FailedPress({item, mine, actions}: {item: Item; mine: Answer; actions: Actions}) {
  const isDone = !!mine.final && isAnsweredAlready(mine.error ?? '');
  // The card goes to "Answered" with what the hub holds: show it there.
  const show = () => {
    answers.discard(item.id);
    requestAnimationFrame(() => cardElement(item.id)?.scrollIntoView({block: 'center'}));
  };
  return (
    <Banner
      data-refusal=""
      status="error"
      title={isDone ? 'Not sent: this question was answered already.' : `Not saved: ${mine.error}`}
      description={
        <>
          <SentFiles text={mine.answer} />
          {`${isDone ? 'Your choice was' : 'Your choice is kept:'} “${plain(asPressed(mine))}”`}
        </>
      }
      endContent={
        <HStack gap={2} wrap="wrap">
          {isDone ? (
            <Button label="Show the answer" variant="primary" onClick={show} />
          ) : (
            <>
              {!mine.final && <Button label="Try again" variant="primary" onClick={() => actions.retry(item)} />}
              <Button label="Discard" variant="ghost" onClick={() => answers.discard(item.id)} />
            </>
          )}
        </HStack>
      }
    />
  );
}

/** A refused press on a computer (#2881): its card takes the mark back from the next one, with the
 *  refusal in view. Not while the person has words in another field. */
function useRefused(mine: Readonly<Record<string, Answer>>) {
  const seen = useRef(new Set<string>());
  useEffect(() => {
    for (const [ask, answer] of Object.entries(mine)) {
      const key = `${ask} ${answer.attempt}`;
      if (answer.phase !== 'failed' || seen.current.has(key)) continue;
      const card = cardElement(ask);
      if (!card) continue;
      seen.current.add(key);
      const typing = document.activeElement;
      if (typing instanceof HTMLTextAreaElement && typing.value && !card.contains(typing)) continue;
      card.focus({preventScroll: true, focusVisible: true} as FocusOptions);
      markMoved();
      card.querySelector('[data-refusal]')?.scrollIntoView({block: 'center'});
    }
  }, [mine]);
}

/** What a press does, in the Inbox and on a Kanban card. `onPressed` runs once the card folds. */
export function useActions(onPressed?: (ask: string) => void): Actions {
  // The card folds at once; the hub saves the answer and holds it for Undo (#1269).
  const press = (item: Item, answer: string, approve: boolean, replaces = cardOf(item.id).isChanging ? item.answer?.answer : undefined, id = pressId(), avoidable?: boolean) => {
    if (!answers.press({ask: item.id, press: id, answer, approve, replaces, avoidable})) return;
    // The card folds and what is below moves under the pointer: the second click of a double one must not answer it.
    movedAt = Date.now();
    setCard(item.id, {isChanging: false, note: undefined});
    onPressed?.(item.id);
  };
  const unsettled = () => !settling(Date.now(), movedAt, false);
  const said = (item: Item) => draftOf(item.id);
  // A press with a file still on its way sends nothing.
  const ready = (item: Item) => !isUploading(cardOf(item.id).files);
  const pick = (item: Item, option: string, isNoted: boolean) => {
    if (!unsettled() || !ready(item)) return;
    const note = said(item);
    // An option that needs a note and has none opens the field instead of sending (#1239).
    if (isNoted && !note) {
      const host = document.activeElement?.closest('[data-card], .astryx-card');
      setCard(item.id, {note: option});
      requestAnimationFrame(() => (cardElement(item.id) ?? host)?.querySelector('textarea')?.focus({preventScroll: true}));
      return;
    }
    press(item, note ? `${option} — ${note}` : option, false);
  };
  return {
    choose: (item, option) => pick(item, option, needsNote(option, item.ask)),
    approve(item) {
      if (!item.merge || !unsettled() || !ready(item)) return;
      press(item, said(item) ? `${APPROVE_MERGE} — ${said(item)}` : APPROVE_MERGE, true);
    },
    notYet: item => pick(item, NOT_YET, true),
    send(item) {
      // Words alone say neither yes nor no to a merge: its two buttons send them.
      if (!item.merge && unsettled() && ready(item) && said(item)) press(item, said(item), false);
    },
    sendNote(item) {
      const {note} = cardOf(item.id);
      if (unsettled() && ready(item) && note !== undefined && said(item)) press(item, `${note} — ${said(item)}`, false);
    },
    sendBack(item) {
      if (!unsettled() || !ready(item)) return;
      const note = said(item);
      press(item, note ? `${SENT_BACK} — ${note}` : SENT_BACK, false, undefined, undefined, true);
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
  const onGoals = useInboxGoals(board, token, skew);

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
  useRefused(mine);

  const {live, sent} = inboxItems(all, kept.filter, Date.now() + skew, id => mine[id] !== undefined || kept.cards[id]?.isChanging === true);
  const {now, later, gone} = inboxOrder(live);
  // With nothing in it the prompt is the page; a hub without the prompt has the empty state.
  const isEmpty = !!board.given && !onGoals.count && isEmptyInbox(all, Date.now() + skew, id => mine[id] !== undefined || kept.cards[id]?.isChanging === true);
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
      <AskCard key={item.id} item={item} board={board} token={token} skew={skew} kept={kept.cards[item.id] ?? {}} mine={mine[item.id]} isMarked={marked === item.id} actions={actions} paneOf={paneOf} />
    ));
  const section = (title: string, items: Item[]) =>
    items.length > 0 && (
      <>
        <Heading level={4} accessibilityLevel={2} color="secondary">{title}</Heading>
        {cards(items)}
      </>
    );

  const chats = board.given?.chats;
  const chatAnswers = chats?.answered ?? [];
  const answered = (items: Item[]) =>
    items.length + chatAnswers.length > 0 && (
      <>
        <Heading level={4} accessibilityLevel={2} color="secondary">Answered</Heading>
        {cards(items)}
        {chatAnswers.map(a => <ChatAnswered key={a.ask} answer={a} onNotMe={retakeAsk} />)}
      </>
    );
  const hasNone = !live.length && !sent.length && !chatAnswers.length;

  return (
    <VStack gap={6}>
      <HStack gap={3} vAlign="start" wrap="wrap">
        <StackItem size="fill" style={{flexBasis: 0, minWidth: 180}}>
          <VStack gap={1}>
            <Heading level={1}>Inbox</Heading>
            {!isEmpty && !!(waiting || onGoals.proposed || onGoals.waiting || onGoals.unanswered) && <Text color="secondary">What blocks work comes first.</Text>}
          </VStack>
        </StackItem>
        {!isEmpty && <Filter value={kept.filter} onChange={setFilter} />}
        <TitleStart />
      </HStack>
      {/* One element, empty or not, so a question that arrives takes nothing from under the person typing. */}
      {board.given && (
        <div style={{width: '100%', maxWidth: isEmpty ? 680 : 'none', marginInline: 'auto', marginTop: isEmpty ? '16vh' : 0}}>
          <GiveTask given={board.given} isPrompt={isEmpty} isAboveSteps={firstSteps(board, isEmpty).length > 0} />
        </div>
      )}
      <FirstSteps board={board} hasField={isEmpty} />
      <FleetAlarm board={board} tab="inbox" />
      {isEmpty && hasNone ? (
        <Text type="supporting" color="secondary" display="block" justify="center">
          Nothing waits for you.
        </Text>
      ) : hasNone && !onGoals.count ? (
        kept.filter.trim() ? (
          <EmptyState headingLevel={2} title="Nothing matches the filter" />
        ) : (
          <EmptyState headingLevel={2} title="Nothing waits for you." />
        )
      ) : (
        <VStack gap={4}>
          {live.length > 0 && waiting === 0 && <Text color="secondary">Nothing else is waiting for you.</Text>}
          {cards(take(now))}
          {onGoals.cards}
          {section('Not urgent', take(later))}
          {onGoals.sections}
          {answered(take(sent))}
          {section('The agent that asked is gone', take(gone))}
        </VStack>
      )}
      {board.given && (
        <div style={{width: '100%', maxWidth: isEmpty && hasNone ? 680 : 'none', marginInline: 'auto'}}>
          <SentTasks given={board.given} hasHosts={hasHosts(board)} skew={skew} under={onGoals.under} />
        </div>
      )}
    </VStack>
  );
}
