// The decisions of a project (#2166), and a goal's newest ones on its page. Which one holds and what
// may be done with it is the hub's to say (`goals.ts`).
import {useEffect, useRef, useState, type ReactNode} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {Icon} from '@astryxdesign/core/Icon';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {List, ListItem} from '@astryxdesign/core/List';
import {Skeleton} from '@astryxdesign/core/Skeleton';
import {Heading, Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import {ChevronDown, ChevronRight} from 'lucide-react';
import type {Board} from '../board.ts';
import {Filter} from '../Filter.tsx';
import {GOAL_PATHS, type Decision, type Decisions} from '../goals.ts';
import {dayTime, day, goalAddress, matches, plural, short} from '../goalsView.ts';
import {useAnswers, useKept} from '../inboxStore.ts';
import {askError, isSettled, useAsked} from '../useAsked.ts';
import {Failed, usePress} from './GoalActs.tsx';
import {Crumb, Dim, Section, Shape, Words} from './goalParts.tsx';
import {AskCard, useActions, useBoardTruth, useCardGuards} from './Inbox.tsx';

/** The newest of a goal's shown before the rest is asked for. */
const CAP = 3;

/** Open questions, each with the Inbox's own card, on a computer. */
export function Asks({ids, board, token, skew, askedAt, paneOf}: {ids: string[]; board: Board; token: string; skew: number; askedAt: number; paneOf: (agent: string) => string | null}) {
  const mine = useAnswers();
  const kept = useKept();
  const actions = useActions();
  useBoardTruth(board, askedAt);
  useCardGuards();
  return ids.map(id => {
    const item = board.inbox!.find(i => i.id === id)!;
    return <AskCard key={id} item={item} board={board} token={token} skew={skew} kept={kept.cards[id] ?? {}} mine={mine[id]} isMarked={false} actions={actions} pane={paneOf(item.lead?.agent ?? item.ask.by)} />;
  });
}

/** One press on a decision. It is keyed by what it does, so the one after it starts afresh. */
function Press({body, label, token}: {body: {do: 'strike'; note: string} | {do: 'undo'; strike: string} | {do: 'is-decision'; answer: string}; label: string; token: string}) {
  const {isMobile} = useAppShellMobile();
  const press = usePress(token);
  return (
    <VStack gap={1} hAlign={isMobile ? 'start' : 'end'}>
      <Button size={isMobile ? 'md' : 'sm'} variant="secondary" label={label} isDisabled={press.isOff} isLoading={press.isSending} onClick={() => void press.send(body)} />
      <Failed press={press} />
    </VStack>
  );
}

/** Who said it, how it was written down, and when. */
function said(d: Decision): string {
  const who = d.noted ? `said in ${d.noted.said === 'chat' ? 'chat' : 'Start new'}, written down by ${short(d.noted.by)}` : d.answeredBy ? `Answered by ${short(d.answeredBy)}` : 'You';
  return `${who} · ${dayTime(d.at)}${d.version ? ` · made for version ${d.version}` : ''}`;
}

function DecisionRow({d, token, mark, markedBy}: {d: Decision; token: string; /** Marked as no decision. */ mark?: boolean; markedBy?: string}) {
  const {isMobile} = useAppShellMobile();
  const [hasWas, setWas] = useState(false);
  const press = mark
    ? <Press key="is-decision" body={{do: 'is-decision', answer: d.id}} label="It is a decision" token={token} />
    : d.canUndo && d.struck ? <Press key="undo" body={{do: 'undo', strike: d.struck.id}} label="Undo" token={token} />
    : d.canStrike ? <Press key="strike" body={{do: 'strike', note: d.id}} label="Strike out" token={token} />
    : undefined;
  const words = d.noted ? `“${d.words}”` : d.words;
  return (
    <ListItem
      align="first-line"
      label={
        <VStack gap={0.5}>
          <Dim>{d.struck ? 'Struck out: does not count' : (d.question ?? 'No question was asked')}</Dim>
          <Words><span style={d.struck ? {textDecoration: 'line-through', color: 'var(--color-text-secondary)'} : undefined}>{words}</span></Words>
        </VStack>
      }
      description={
        <VStack gap={0.5} hAlign="start">
          {d.changes && <Dim>{`Changes what you decided on ${day(d.changes.at)}: ${d.changes.question ? `${d.changes.question} ` : ''}${d.changes.words}`}</Dim>}
          <Dim>{markedBy ? `${said(d)} · marked as no decision by ${short(markedBy)}` : said(d)}</Dim>
          {d.struck && <Dim>{`struck out by you · ${dayTime(d.struck.at)}`}</Dim>}
          {d.was !== undefined && <Button size={isMobile ? 'md' : 'sm'} variant="ghost" label={hasWas ? 'Hide the earlier words' : 'Show the earlier words'} aria-expanded={hasWas} onClick={() => setWas(!hasWas)} />}
          {hasWas && <Dim>{`“${d.was}”`}</Dim>}
          {isMobile && press}
        </VStack>
      }
      endContent={isMobile ? undefined : press}
    />
  );
}

/** A card of decisions; the older ones are one press away. */
function Rows({decisions, token, isWhole}: {decisions: Decision[]; token: string; isWhole?: boolean}) {
  const [isOpen, setOpen] = useState(false);
  const shown = isOpen || isWhole ? decisions : decisions.slice(0, CAP);
  return (
    <Card padding={0}>
      <List hasDividers density="balanced">
        {shown.map(d => <DecisionRow key={d.id} d={d} token={token} />)}
        {decisions.length > shown.length && <ListItem label={<Text color="secondary">{`${decisions.length - shown.length} older`}</Text>} endContent={<Icon icon={ChevronDown} color="secondary" size="sm" />} onClick={() => setOpen(true)} />}
      </List>
    </Card>
  );
}

export const decisionsAddress = (project: string) => `#goals/decisions/${encodeURIComponent(project)}`;

/** On a goal's page: the newest, and the way to the rest. */
export function GoalDecisions({project, decisions, all, failed, token}: {project: string; decisions?: Decision[]; all?: number; /** The hub's words where they cannot be read. */ failed?: string; token: string}) {
  const {isMobile} = useAppShellMobile();
  if (failed) {
    return (
      <Section title="Decisions">
        <Dim>{failed}</Dim>
      </Section>
    );
  }
  // Left out while the hub still reads its book: neither a number nor "none".
  if (!decisions?.length) return null;
  return (
    <Section title="Decisions" end={<Button size={isMobile ? 'md' : 'sm'} variant="secondary" label={`All ${all}`} href={decisionsAddress(project)} />}>
      <Rows decisions={decisions} token={token} isWhole />
    </Section>
  );
}

const Under = ({title, tag, children}: {title: ReactNode; tag?: ReactNode; children: ReactNode}) => (
  <VStack gap={2}>
    <HStack gap={2} hAlign="between" vAlign="center" wrap="wrap">
      <h3 style={{margin: 0, minWidth: 0}}><Text weight="medium" display="block" wordBreak="break-word">{title}</Text></h3>
      {tag}
    </HStack>
    {children}
  </VStack>
);

/** A line that says how many more there are, with the button that shows them. */
function More({says, isShown, onClick}: {says: string; isShown: boolean; onClick: () => void}) {
  const {isMobile} = useAppShellMobile();
  return (
    <HStack gap={3} vAlign="center" wrap="wrap">
      <StackItem size="fill" style={{minWidth: 200}}><Dim>{says}</Dim></StackItem>
      <Button size={isMobile ? 'md' : 'sm'} variant="secondary" aria-expanded={isShown} label={isShown ? 'Hide them' : 'Show them'} onClick={onClick} />
    </HStack>
  );
}

export function DecisionsPage({project, isByLeads, board, token, skew, askedAt, paneOf}: {project: string; isByLeads?: boolean; board: Board; token: string; skew: number; askedAt: number; paneOf: (agent: string) => string | null}) {
  const {isMobile} = useAppShellMobile();
  const path = GOAL_PATHS.decisions(project);
  const page = useAsked<Decisions>(path, token, 3000);
  const [filter, setFilter] = useState('');
  const [hasComments, setComments] = useState(false);
  const [hasLeads, setLeads] = useState(!!isByLeads);
  const leads = useAsked<Decisions>(GOAL_PATHS.byLeads(project), token, 3000, hasLeads);
  const top = useRef<HTMLDivElement>(null);
  const isDrawn = page !== null;
  useEffect(() => {
    if (isDrawn) top.current?.focus();
  }, [isDrawn]);
  const byLeadsAt = useRef<HTMLDivElement>(null);
  const isThere = leads !== null;
  useEffect(() => {
    if (isByLeads && isThere) byLeadsAt.current?.scrollIntoView({block: 'start'});
  }, [isByLeads, isThere]);

  /** What is said where the hub did not give what was asked. */
  const refused = (asked: string) => `The hub says: ${askError(asked, token) ?? 'no answer'}. Asking again.`;
  const has = (d: Decision) => matches(filter, d.question, d.words, d.was);
  const groupsOf = (from: Decisions | null) => (from?.groups ?? []).map(g => ({...g, decisions: g.decisions.filter(has)})).filter(g => g.decisions.length);
  const groups = groupsOf(page);
  const comments = page?.comments.filter(has) ?? [];
  const questions = (page?.open ?? []).flatMap(o => ('ask' in o ? board.inbox?.filter(i => i.id === o.ask) ?? [] : [])).filter(i => matches(filter, i.ask.question));
  const asks = (page?.open ?? []).flatMap(o => ('goal' in o && matches(filter, o.goal.text) ? [o] : []));
  const made = groups.flatMap(g => g.decisions);
  const counts = !page ? null : filter.trim()
    ? {open: questions.length + asks.length, made: made.filter(d => !d.struck).length, struck: made.filter(d => d.struck).length}
    : page.counts;

  const group = (g: NonNullable<Decisions['groups']>[number]) => (
    <Under
      key={g.goal?.id ?? ''}
      title={g.goal ? <Link href={goalAddress(g.goal.id)} color="primary">{g.goal.text}</Link> : `No goal: for all of ${project}`}
      tag={g.goal?.reached ? <Token size="sm" color="green" label="Reached" /> : undefined}>
      <Rows decisions={g.decisions} token={token} isWhole={!!filter.trim()} />
    </Under>
  );

  return (
    <VStack gap={6}>
      <VStack gap={3}>
        <Crumb project={project} />
        <HStack gap={3} vAlign="end" wrap="wrap">
          <StackItem size="fill" style={{minWidth: 220}}>
            <VStack gap={1}>
              <div ref={top} tabIndex={-1} style={{outline: 'none'}}>
                <Heading level={isMobile ? 2 : 1} accessibilityLevel={1}>Decisions</Heading>
              </div>
              {counts && <Text color="secondary" display="block">{`${counts.open} open, ${counts.made} made, ${counts.struck} struck out${filter.trim() ? ` with “${filter.trim()}”` : ''}. All goals of ${project}.`}</Text>}
              {page?.chatSince && <Dim>{`Decisions made in a chat are written down from ${new Date(page.chatSince).toLocaleDateString('en-GB', {day: 'numeric', month: 'short', year: 'numeric'})}. Before that day, only answers on a card are here.`}</Dim>}
            </VStack>
          </StackItem>
          {page && <Filter value={filter} onChange={setFilter} />}
        </HStack>
      </VStack>
      {!page ? (
        isSettled(path, token)
          ? <EmptyState headingLevel={2} title="No decisions to show yet" description={refused(path)} />
          : [0, 1, 2].map(i => <Skeleton key={i} height={20} width="100%" index={i} />)
      ) : (
        <>
          {(questions.length > 0 || asks.length > 0) && (
            <Section title="Open">
              {!isMobile && <Asks ids={questions.map(i => i.id)} board={board} token={token} skew={skew} askedAt={askedAt} paneOf={paneOf} />}
              {(isMobile ? questions : []).map(i => (
                <Card key={i.id} padding={0}>
                  <List density="spacious">
                    <ListItem href={`#inbox/${encodeURIComponent(i.id)}`} align="first-line" startContent={<Shape state="asking" label="waits for you" />} label={<Words>{i.ask.question}</Words>} endContent={<Icon icon={ChevronRight} color="secondary" size="sm" />} />
                  </List>
                </Card>
              ))}
              {asks.map(o => (
                <Card key={`${o.goal.id} ${o.kind}`} padding={0}>
                  <List density="spacious">
                    <ListItem href={goalAddress(o.goal.id)} align="first-line" startContent={<Shape state="asking" label="waits for you" />} label={<Words>{o.kind === 'close' ? 'Is this goal reached?' : 'Change this goal?'}</Words>} description={<Dim>{o.goal.text}</Dim>} endContent={<Icon icon={ChevronRight} color="secondary" size="sm" />} />
                  </List>
                </Card>
              ))}
            </Section>
          )}
          {!made.length && !comments.length && !questions.length && !asks.length && (
            <EmptyState headingLevel={2} isCompact title={filter.trim() ? 'Nothing matches the filter' : 'No decision yet'} />
          )}
          {groups.length > 0 && <Section title="Made"><VStack gap={5}>{groups.map(group)}</VStack></Section>}
          {comments.length > 0 && (
            <VStack gap={2}>
              <More says={`${plural(comments.length, 'answer was', 'answers were')} only a question or a comment, not a decision.`} isShown={hasComments} onClick={() => setComments(!hasComments)} />
              {hasComments && (
                <Card padding={0}>
                  <List hasDividers density="balanced">
                    {comments.map(d => <DecisionRow key={d.id} d={d} token={token} mark markedBy={d.markedBy} />)}
                  </List>
                </Card>
              )}
            </VStack>
          )}
          {page.byLeads > 0 && (
            <VStack gap={4} ref={byLeadsAt}>
              <More says={`${plural(page.byLeads, 'more question was', 'more questions were')} answered by leads, without you.`} isShown={hasLeads} onClick={() => setLeads(!hasLeads)} />
              {hasLeads && (leads ? groupsOf(leads).map(group)
                : isSettled(GOAL_PATHS.byLeads(project), token) ? <Dim>{refused(GOAL_PATHS.byLeads(project))}</Dim>
                : <Skeleton height={20} width="100%" />)}
            </VStack>
          )}
        </>
      )}
    </VStack>
  );
}
