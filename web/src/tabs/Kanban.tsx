import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {useMemo, type ReactNode} from 'react';
import {Badge} from '@astryxdesign/core/Badge';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {Collapsible} from '@astryxdesign/core/Collapsible';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {Grid} from '@astryxdesign/core/Grid';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {Heading, Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import {Tooltip} from '@astryxdesign/core/Tooltip';
import {folded} from '../answers.ts';
import {OpenPane, usePanes} from '../OpenPane.tsx';
import {age, taskState, TERMINAL, type Board} from '../board.ts';
import {headingOf, isShort, optParts, refLabel, shortText, webUrl} from '../inbox.ts';
import {PlainWords} from '../PlainWords.tsx';
import {SentFiles} from '../Attach.tsx';
import {isUploading, plain} from '../attach.ts';
import {setFilter, setOpen, useAnswers, useKept} from '../inboxStore.ts';
import {column, COLUMN_CAP, COLUMNS, kanbanCards, matching, yoursFirst, type Fleet, type KCard} from '../kanban.ts';
import {useGrowing} from '../useGrowing.ts';
import {Context, QuestionBody, QuestionLinks, FailedPress, ManyRepos, NoteBox, OnTheWay, Options, lateLine, manyReposOf, Name, useActions, useBoardTruth, SendBack, WhyYou} from './Inbox.tsx';
import {Filter} from '../Filter.tsx';
import {taskAddress} from '../taskView.ts';
import {waitWords} from '../waits.ts';
import {named, seatOf} from '../team.ts';
import {AgentLink, RunsOn} from '../agentLink.tsx';
import {ForGoal, LedGoals} from '../ForGoal.tsx';
import {Members} from './marks.tsx';
import {TitleStart} from '../StartNew.tsx';

const short = (id: string) => id.split('/').pop() ?? id;
const since = (at: string) => age(Date.now() - Date.parse(at));
const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? '' : 's'}`;
/** A reason this short is a Token; a longer one is text that wraps. */
const TOKEN_LENGTH = 40;

const Small = ({children}: {children: ReactNode}) => <Text type="supporting" color="secondary" hasTabularNumbers wordBreak="break-word">{children}</Text>;

function Reason({text}: {text?: string}) {
  if (!text) return null;
  return text.length <= TOKEN_LENGTH ? (
    <HStack>
      <Token size="sm" color="orange" label={text} />
    </HStack>
  ) : (
    <Text type="supporting" wordBreak="break-word">{text}</Text>
  );
}

function Head({name, task, at, agent}: {name: string; /** The card's task: its page (#3251) has the web address. */ task?: string; at: string; /** The card is this agent's, not a task's. */ agent?: string}) {
  return (
    <HStack gap={2} hAlign="between" vAlign="start">
      <StackItem size="fill">
        {agent ? (
          <AgentLink agent={agent} name={name} />
        ) : task ? (
          <Link href={taskAddress(task)} hasUnderline><Text type="code" wordBreak="break-all">{name}</Text></Link>
        ) : (
          <Text type="code" wordBreak="break-all">{name}</Text>
        )}
      </StackItem>
      <Small>{since(at)}</Small>
    </HStack>
  );
}

function WorkCard({card, board, fleet, pane}: {card: KCard; board: Board; fleet: Fleet; pane: string | null}) {
  const isPhone = useAppShellMobile().isMobile;
  const {task, spawn} = card;
  const {head: who, member} = card.who ? named(board as never, card.who, task?.lead) : {head: null, member: undefined};
  const seat = card.who ? seatOf(board as never, card.who, task?.lead) : '';
  const agent = card.who ? fleet.agents[card.who] : undefined;
  if (spawn) {
    const tries = spawn.phase?.tries || spawn.phase?.attempt || 0;
    return (
      <Card padding={3} data-row="">
        <VStack gap={1}>
          <Head name={spawn.request.target} at={card.since} />
          <Small>
            {`${spawn.request.host} · asked by `}
            <AgentLink agent={seat} type="supporting" />
            {tries > 1 && ` · try ${tries}`}
          </Small>
          <Reason text={card.reason} />
        </VStack>
      </Card>
    );
  }
  const name = task ? card.id!.replace(/^task:/, '') : member ? `${who}’s team` : who!;
  const title = task && task.title !== card.id ? task.title : undefined;
  const where = task ? (who ? (agent?.host ?? 'gone') : null) : agent?.host;
  const outcome = card.col === 'done' && task ? taskState(task) : undefined;
  return (
    <Card padding={3} data-row="">
      <VStack gap={1}>
        <Head name={name} task={task ? card.id! : undefined} at={card.since} agent={task ? undefined : seat} />
        {title && <Text color={task ? 'primary' : 'secondary'} wordBreak="break-word">{title}</Text>}
        <ForGoal task={task} board={board} />
        {!task && <LedGoals agent={seat} board={board} />}
        <HStack gap={1} vAlign="center">
          {task && (who ? <AgentLink agent={seat} color="secondary" /> : <Small>no owner</Small>)}
          {where && (
            <StackItem style={{flexShrink: 0}}>
              <Small>{task ? `· ${where}` : where}</Small>
            </StackItem>
          )}
          <StackItem style={{flexShrink: 0, marginInlineStart: 'var(--spacing-2)'}}>
            <OpenPane to={pane} isFinger={isPhone} />
          </StackItem>
        </HStack>
        {task && card.who && !member && <RunsOn agent={card.who} />}
        {member && <Members id={card.id ?? card.agent!} agents={[card.who!]} withRuns={!!task} />}
        {outcome && outcome !== 'completed' && (
          <HStack>
            <Token size="sm" color={outcome === 'failed' ? 'red' : 'default'} label={outcome} />
          </HStack>
        )}
        {card.wait && <Text type="supporting" weight="medium" display="block" wordBreak="break-word">{waitWords(card.wait)}</Text>}
        {/* A wait for a task before it says the whole of it: nothing records since when. */}
        {!(card.wait && !card.wait.since) && <Reason text={card.reason} />}
      </VStack>
    </Card>
  );
}

type Asked = {board: Board; fleet: Fleet; skew: number};

/** A question opens in place. The Inbox's own rows and rules answer it; an implementer's is its lead's. */
function QuestionCard({card, board, fleet, skew, isOpen, pane}: Asked & {card: KCard; isOpen: boolean; pane: string | null}) {
  const isPhone = useAppShellMobile().isMobile;
  const id = card.askId!;
  const ask = card.ask!;
  const item = board.inbox?.find(i => i.id === id);
  const mine = useAnswers()[id];
  const kept = useKept().cards[id] ?? {};
  const actions = useActions();
  const task = ask.task ? fleet.tasks[ask.task] : undefined;
  const url = item?.lead?.url ?? task?.url;
  const reference = item?.lead?.reference ?? (url && webUrl(url) ? refLabel(url) : ask.task?.replace(/^task:/, ''));
  const going = item && folded(item, mine);
  const many = manyReposOf(ask, item?.lead?.url, item?.lead?.reference, task?.url);
  const late = lateLine(mine);
  const {member: asker} = named(board as never, item?.lead?.agent ?? ask.by, task?.lead);
  const pictures = board.images?.[id]?.length ?? 0;
  return (
    <ManyRepos value={many}>
      <Card padding={3} data-row="">
        <Collapsible isOpen={isOpen} onOpenChange={open => setOpen(`ask:${id}`, open)} trigger={
          // The trigger's own wrapper is as wide as its content asks: without this a long name widens it past the card.
          <VStack gap={1} style={{contain: 'inline-size'}}>
            <Text weight="medium" display="block" textWrap="wrap" wordBreak="break-word"><PlainWords text={headingOf(id, ask, board.state.tasks, many)} /></Text>
            <Name>{named(board as never, item?.lead?.agent ?? ask.by, task?.lead).head}</Name>
            <Small>{[reference, since(ask.since)].filter(Boolean).join(' · ')}</Small>
            {!item && <Small>Its lead answers this one.</Small>}
          </VStack>
        }>
          {isOpen && (
            <VStack gap={3} paddingBlockStart={3}>
              {isShort(ask.question) ? <QuestionLinks text={ask.question} /> : <QuestionBody text={ask.question} />}
              {asker && <Small>{'Asked by '}<AgentLink agent={item?.lead?.agent ?? ask.by} name={asker} type="supporting" /></Small>}
              <Context text={ask.context} question={ask.question} cause={ask.cause} />
              {pictures > 0 && (
                <Text display="block">
                  {plural(pictures, 'picture')}
                  {item && <>, <Link href={`#inbox/${encodeURIComponent(id)}`} hasUnderline>open it in the Inbox</Link></>}
                </Text>
              )}
              {!item && (
                <>
                  {ask.options?.map((option, i) => (
                    <Text key={i} display="block" wordBreak="break-word">{`${i + 1}. ${shortText(optParts(option).label, many)}`}</Text>
                  ))}
                  {ask.recommendation && <Small>{`Recommended: ${ask.recommendation}`}</Small>}
                </>
              )}
              {item && going && <OnTheWay item={item} mine={mine} skew={skew} answer={going} />}
              {!going && (late ? <Text display="block" wordBreak="break-word">{late}</Text> : item?.answer && (
                <>
                  <SentFiles text={item.answer.answer} />
                  <Small>{`Answered: ${plain(item.answer.answer)}`}</Small>
                </>
              ))}
              {item && !item.answer && !going && (
                <>
                  {mine?.phase === 'failed' && <FailedPress item={item} mine={mine} actions={actions} />}
                  {kept.note === undefined ? (
                    <>
                      {!item.ask.options?.length && <Small>No options: write your answer in the Inbox.</Small>}
                      <Options item={item} isDisabled={isUploading(kept.files)} onChoose={option => actions.choose(item, option)} />
                      {!!item.ask.options?.length && <SendBack item={item} kept={kept} actions={actions} />}
                      {kept.draft?.trim() && <Small>{`Your note goes with the pick: “${kept.draft.trim()}”`}</Small>}
                    </>
                  ) : (
                    <NoteBox item={item} kept={kept} actions={actions} />
                  )}
                </>
              )}
              <WhyYou item={item ?? {id, ask}} />
              {item && <Link href={`#inbox/${encodeURIComponent(id)}`}>Open in the Inbox</Link>}
            </VStack>
          )}
        </Collapsible>
        <OpenPane to={pane} isFinger={isPhone} />
      </Card>
    </ManyRepos>
  );
}

/** A column or a group: its cards are built only while it is open, and only so many at first. */
function Group({id, label, cards, isOpenAtFirst, yours, card}: {id: string; label: string; cards: KCard[]; isOpenAtFirst: boolean; yours?: number; card: (c: KCard) => ReactNode}) {
  const {open} = useKept();
  const isOpen = open[id] ?? isOpenAtFirst;
  const shown = open[`all:${id}`] ? cards : cards.slice(0, COLUMN_CAP);
  const drawn = useGrowing(shown.length, 6);
  return (
    <Card variant="muted" padding={3}>
      <Collapsible chevronPosition="start" isOpen={isOpen} onOpenChange={next => setOpen(id, next)} trigger={
        <HStack gap={2} vAlign="center">
          <Heading level={3} accessibilityLevel={2}>{label}</Heading>
          <Badge label={yours ?? cards.length} variant={yours ? 'warning' : 'neutral'} />
        </HStack>
      }>
        {isOpen && (
          <VStack gap={2} paddingBlockStart={3}>
            {shown.slice(0, drawn).map(card)}
            {!cards.length && <Small>–</Small>}
            {cards.length > shown.length && <Button label={`show all ${cards.length}`} variant="ghost" onClick={() => setOpen(`all:${id}`, true)} />}
          </VStack>
        )}
      </Collapsible>
    </Card>
  );
}

export function KanbanTab({board, token, skew, askedAt}: {board: Board; token: string; skew: number; askedAt: number}) {
  useBoardTruth(board, askedAt);
  const fleet = board.state as unknown as Fleet;
  const {filter, open} = useKept();
  const mine = useAnswers();
  // As the Inbox's number: a question that is answered, or whose answer is on its way, waits no more.
  const inbox = board.inbox ?? [];
  const onTheWay = new Set(inbox.filter(i => i.answer || folded(i, mine[i.id])).map(i => i.id));
  const all = useMemo(() => kanbanCards(fleet, Date.now(), board.waits), [fleet, board.waits]);
  const paneOf = usePanes(token, all.length > 0);
  const cards = matching(all, fleet, filter, board.under);
  const agents = Object.values(fleet.agents);
  const count = (...states: string[]) => agents.filter(a => states.includes(a.state ?? '')).length;
  const openTasks = Object.values(fleet.tasks).filter(t => !TERMINAL.includes(taskState(t) ?? '')).length;
  const draw = (c: KCard) =>
    c.ask ? (
      <QuestionCard key={c.askId} card={c} board={board} fleet={fleet} skew={skew} isOpen={open[`ask:${c.askId}`] ?? false} pane={paneOf(board.inbox?.find(i => i.id === c.askId)?.lead?.agent ?? c.ask.by)} />
    ) : (
      <WorkCard key={c.id ?? c.agent} card={c} board={board} fleet={fleet} pane={paneOf(c.agent ?? c.who ?? '')} />
    );
  const owner = column(cards, 'owner');
  const idle = column(cards, 'idle');
  // A team's idle agents are counted, not named.
  const inTeams = idle.filter(c => board.under?.[c.agent!]);
  return (
    <VStack gap={6}>
      <HStack gap={3} vAlign="start" wrap="wrap">
        <StackItem size="fill" style={{flexBasis: 0, minWidth: 180}}>
          <VStack gap={1}>
            <Heading level={1}>Kanban</Heading>
            <Text color="secondary">
              {plural(agents.length, 'agent')}: {count('working')} working, {count('idle', 'done')} idle{count('blocked') ? `, ${count('blocked')} blocked` : ''}. {plural(openTasks, 'open task')}.
            </Text>
          </VStack>
        </StackItem>
        <Filter value={filter} onChange={setFilter} />
        <TitleStart />
      </HStack>
      {!cards.length ? (
        filter.trim() ? (
          <EmptyState headingLevel={2} title="Nothing matches the filter" />
        ) : (
          <EmptyState headingLevel={2} title="No tasks yet" actions={<Button label="Start with a goal" variant="secondary" href="#goals" />} />
        )
      ) : (
        <>
          <Grid columns={{minWidth: 320, repeat: 'fill'}} gap={4} align="start">
            {COLUMNS.map(([col, label]) => {
              const you = col === 'you' ? yoursFirst(column(cards, col), new Set(inbox.map(i => i.id)), onTheWay) : undefined;
              return <Group key={col} id={col} label={label} cards={you?.cards ?? column(cards, col)} yours={you?.yours} isOpenAtFirst={col !== 'done'} card={draw} />;
            })}
          </Grid>
          {owner.length > 0 && <Group id="owner" label="Needs an owner" cards={owner} isOpenAtFirst={false} card={draw} />}
          {idle.length > 0 && (
            <HStack gap={1.5} wrap="wrap">
              <Small>Idle, no task:</Small>
              {idle.filter(c => !inTeams.includes(c)).map(c => (
                <Tooltip key={c.agent} content={`${fleet.agents[c.agent!].host} · ${fleet.agents[c.agent!].state} for ${since(c.since)}`}>
                  <span><AgentLink agent={c.agent!} color="secondary" /></span>
                </Tooltip>
              ))}
              {inTeams.length > 0 && (
                <Tooltip content={inTeams.map(c => short(c.agent!)).join(', ')}>
                  <Small>{`${inTeams.length} in teams`}</Small>
                </Tooltip>
              )}
            </HStack>
          )}
        </>
      )}
    </VStack>
  );
}
