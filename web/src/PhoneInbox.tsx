// The Inbox on a phone (#1504): a list, and one question a screen at the card's own address,
// `#inbox/<id>`. The same board, presses and drafts as the cards of a wide screen.
import {FleetAlarm} from './Alerts.tsx';
import {ChatAnswered} from './FromChats.tsx';
import {Fragment, useLayoutEffect, useRef, useState, type ReactNode} from 'react';
import {FirstSteps} from './FirstSteps.tsx';
import {firstSteps} from './firstSteps.ts';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {Icon} from '@astryxdesign/core/Icon';
import {HStack, Layout, LayoutContent, LayoutFooter, LayoutHeader, VStack} from '@astryxdesign/core/Layout';
import {List, ListItem} from '@astryxdesign/core/List';
import {Heading, Text} from '@astryxdesign/core/Text';
import {ChevronLeft, ChevronRight} from 'lucide-react';
import {AnswerCard} from './AnswerCard.tsx';
import {folded} from './answers.ts';
import {age, hasHosts, type Board} from './board.ts';
import {ExtLink} from './ExtLink.tsx';
import {GiveTask, SentTasks} from './GiveTask.tsx';
import {goalAddress, spelled} from './goalsView.ts';
import {usePanes} from './OpenPane.tsx';
import {PlainWords} from './PlainWords.tsx';
import {headingOf, inboxItems, inboxOrder, isShort, refLabel, webUrl, type Item} from './inbox.ts';
import {setCard, useAnswers, useKept, retakeAsk} from './inboxStore.ts';
import {useKeptInSight, useSeen} from './seen.ts';
import {StateMark, type Mark} from './StateMark.tsx';
import {agentRows, type AgentRow} from './tables.ts';
import {useInboxGoals} from './Late.tsx';
import {AgentLink, ForGoal, Answered, AskerListed, AskerMark, Blocks, Context, FailedPress, GoneNote, ManyRepos, OnTheWay, QuestionBody, QuestionLinks, Shot, cardKeys, lateLine, manyReposOf, markMoved, useActions, useBoardTruth,
  useCardGuards, WhyYou} from './tabs/Inbox.tsx';

const short = (id: string) => id.split('/').pop() ?? id;
const ago = (since: string, skew: number) => age(Date.now() + skew - Date.parse(since));
const href = (id: string) => `#inbox/${encodeURIComponent(id)}`;

/** Whether the history entry behind is where the question was opened: the list, or a goal. */
let isBehind = false;
addEventListener('hashchange', event => (isBehind = /^#(inbox$|goals\/)/.test(new URL(event.oldURL).hash)));
/** Back there when it is behind, so Back does not return to the question; else to the list. */
const toList = () => (isBehind ? history.back() : location.replace('#inbox'));

type Props = {board: Board; token: string; skew: number; askedAt: number};

/** A card's heading, and whether its short links must name their repository (#1498). */
function headingFor(item: Item, board: Board) {
  const task = item.ask.task ? (board.state.tasks[item.ask.task] as {url?: string | null} | undefined) : undefined;
  const many = manyReposOf(item.ask, item.lead?.url, item.lead?.reference, task?.url);
  return {many, heading: headingOf(item.id, item.ask, board.state.tasks, many)};
}

function Group({title, count, mark, children}: {title: string; count?: number; mark?: Mark; children: ReactNode}) {
  return (
    <VStack gap={2}>
      <Heading level={5} accessibilityLevel={2} color="secondary">
        {/* The group that needs you says so in its hue as well as in its words. */}
        <span style={mark === 'asking' ? {color: 'var(--color-text-orange)'} : undefined}>{count === undefined ? title : `${title} ${count}`}</span>
      </Heading>
      <Card padding={0}>
        <List hasDividers density="spacious">
          {children}
        </List>
      </Card>
    </VStack>
  );
}

const ARROW = <Icon icon={ChevronRight} color="secondary" />;

/** `opens`: a line of "Needs you", drawn with an arrow. */
function Row({to, mark, state, label, description, since, opens}: {to: string; mark: Mark; state: string; label: string; description: ReactNode; since?: string; opens?: boolean}) {
  return (
    <ListItem
      href={to}
      startContent={<StateMark state={mark} label={state} />}
      label={<Text display="block" weight="medium" textWrap="wrap" wordBreak="break-word"><PlainWords text={label} /></Text>}
      description={<Text type="supporting" color="secondary" display="block" wordBreak="break-word">{description}</Text>}
      endContent={since ? <Text type="supporting" color="secondary" hasTabularNumbers textWrap="nowrap">{since}</Text> : opens ? ARROW : undefined}
    />
  );
}

/** How many of the working agents the list shows before "N more". */
const SHOWN = 3;

function Agents({board, token, skew}: {board: Board; token: string; skew: number}) {
  const rows = agentRows(board, '');
  const paneOf = usePanes(token, rows.length > 0);
  const since = (id: string) => (board.state.episodes?.[id] as {since?: string} | undefined)?.since;
  // `waiting` is a pause the fleet ends itself.
  const stuck = rows.filter(a => a.stuck && a.stuck.cause !== 'waiting');
  const working = rows.filter(a => a.state === 'working' && !stuck.includes(a));
  const why = ({stuck: s}: AgentRow) => [s?.cause, s?.detail].filter(Boolean).join(': ');
  return (
    <>
      {working.length > 0 && (
        <Group title="Working" count={working.length}>
          {working.slice(0, SHOWN).map(a => (
            <Row key={a.id} to={paneOf(a.id) ?? '#agents'} mark="working" state="working" label={short(a.id)} description={a.tasks[0]?.title || a.tasks[0]?.name || a.role || a.host} since={ago(a.since, skew)} />
          ))}
          {working.length > SHOWN && <ListItem href="#agents" label={`${working.length - SHOWN} more`} endContent={<Icon icon={ChevronRight} color="secondary" />} />}
        </Group>
      )}
      {stuck.length > 0 && (
        <Group title="Stuck" count={stuck.length}>
          {stuck.map(a => (
            <Row key={a.id} to={paneOf(a.id) ?? '#agents'} mark="stuck" state="stuck" label={short(a.id)} description={why(a)} since={ago(since(a.id) ?? a.since, skew)} />
          ))}
        </Group>
      )}
    </>
  );
}

export function PhoneList({board, token, skew, askedAt}: Props) {
  const onGoals = useInboxGoals(board, token, skew);
  const mine = useAnswers();
  const actions = useActions();
  const kept = useKept();
  useBoardTruth(board, askedAt);
  useCardGuards();
  const all = board.inbox ?? [];
  // No filter here: the list is short enough to read, and has no field for one.
  const {live, sent} = inboxItems(all, '', Date.now() + skew, id => mine[id] !== undefined || kept.cards[id]?.isChanging === true);
  const heading = (item: Item) => headingFor(item, board).heading;
  const {now, later, gone} = inboxOrder(live);
  const isEmpty = !!board.given && !live.length && !sent.length && !onGoals.count;
  const open = (items: Item[]) => items.filter(i => !folded(i, mine[i.id]));
  const waiting = open(live).length;
  const rows = (items: Item[]) =>
    items.map(item => (
      <Row
        key={item.id}
        opens
        to={href(item.id)}
        // A gone asker's question that blocks work still needs you.
        mark={item.gone && !item.blocks ? 'down' : 'asking'}
        state={item.gone && !item.blocks ? 'the asker is gone' : 'needs you'}
        label={heading(item)}
        description={
          <>
            {item.blocks && <><span style={{color: 'var(--color-text-orange)', fontWeight: 600}}>Blocks work</span>{' · '}</>}
            {[short(item.lead?.agent ?? item.ask.by), spelled(item.ask.since, Date.now() + skew), mine[item.id]?.phase === 'failed' && 'not sent'].filter(Boolean).join(' · ')}
          </>
        }
      />
    ));
  const goals = board.goals?.proposed ?? [];
  const goalRows = goals.map(goal => (
    <Row key={goal.id} opens to={goalAddress(goal.id)} mark="asking" state="needs you" label={`New goal: ${goal.text}`} description={`${goal.checked ? `Checked by ${short(goal.checked.by)}` : `Written by ${short(goal.by)}`} · ${spelled(goal.at, Date.now() + skew)}`} />
  ));
  const stuckAsks = board.goals?.unanswered ?? [];
  const [shown, setShown] = useState<string>();
  const notices = stuckAsks.map(ask =>
    shown === ask.id && onGoals.notice ? (
      <Fragment key={ask.id}>{onGoals.notice(ask.id)}</Fragment>
    ) : (
      <ListItem
        key={ask.id}
        onClick={() => setShown(ask.id)}
        endContent={ARROW}
        startContent={<StateMark state="asking" label="needs you" />}
        label={<Text display="block" weight="medium" textWrap="wrap">The coordinator does not answer</Text>}
        description={<Text type="supporting" color="secondary" display="block" wordBreak="break-word">{`A question of ${short(ask.by)} waits · ${spelled(ask.since, Date.now() + skew)}`}</Text>}
      />
    ),
  );
  const groups: [string, Item[], Mark?][] = [
    ['Needs you', open(now), 'asking'],
    ['Not urgent', open(later)],
    ['The agent that asked is gone', open(gone)],
  ];
  return (
    <VStack gap={5}>
      <Heading level={1}>Inbox</Heading>
      {/* Nothing above the field but the title: with a keyboard up, Send has to stay over it. */}
      {board.given && (
        <GiveTask given={board.given} isPrompt={isEmpty} isAboveSteps={firstSteps(board, isEmpty).length > 0} />
      )}
      <FirstSteps board={board} hasField={isEmpty} />
      <FleetAlarm board={board} tab="inbox" />
      {/* What was just chosen, with its Undo, and what did not go through. */}
      {all.map(item => {
        const answer = mine[item.id];
        const going = folded(item, answer);
        const late = lateLine(answer);
        if (going) return <OnTheWay key={item.id} item={item} mine={answer} skew={skew} answer={going} heading={heading(item)} />;
        if (answer?.phase === 'failed') {
          return (
            <VStack key={item.id} gap={1}>
              <Text weight="medium" wordBreak="break-word"><PlainWords text={heading(item)} /></Text>
              <FailedPress item={item} mine={answer} actions={actions} />
            </VStack>
          );
        }
        if (late) return <Text key={item.id} wordBreak="break-word">{late}</Text>;
        return null;
      })}
      {isEmpty ? (
        <Text type="supporting" color="secondary" display="block" justify="center">Nothing waits for you.</Text>
      ) : (
        !waiting && !onGoals.waiting && !onGoals.proposed && !onGoals.unanswered && !onGoals.failed && <Text color="secondary">Nothing waits for you.</Text>
      )}
      {groups.map(([title, items, mark]) => {
        const more = mark ? [...goalRows, ...notices] : [];
        return items.length + more.length > 0 && (
          <Group key={title} title={title} count={items.length + more.length} mark={mark}>
            {rows(items)}
            {more}
          </Group>
        );
      })}
      {onGoals.sections}
      {(sent.some(item => !folded(item, mine[item.id]) && mine[item.id]?.phase !== 'failed') || !!board.given?.chats?.answered.length) && (
        <Heading level={5} accessibilityLevel={2} color="secondary">Answered</Heading>
      )}
      {sent
        .filter(item => !folded(item, mine[item.id]) && mine[item.id]?.phase !== 'failed')
        .map(item => (
          <Answered
            key={item.id}
            item={item}
            mine={mine[item.id]}
            heading={heading(item)}
            onChange={() => {
              setCard(item.id, {isChanging: true});
              location.hash = href(item.id);
            }}
          />
        ))}
      {board.given?.chats?.answered.map(a => <ChatAnswered key={a.ask} answer={a} onNotMe={retakeAsk} />)}
      <Agents board={board} token={token} skew={skew} />
      {board.given && <SentTasks given={board.given} hasHosts={hasHosts(board)} skew={skew} under={onGoals.under} />}
    </VStack>
  );
}

/** One question: who asks, what, and at the bottom, always in reach, the answer. */
export function QuestionScreen({item, board, token, skew, askedAt, banner}: Props & {item: Item; banner?: ReactNode}) {
  const {id, ask, answer, lead} = item;
  const kept = useKept().cards[id] ?? {};
  const mine = useAnswers()[id];
  const actions = useActions(toList);
  const paneOf = usePanes(token, true);
  const pane = paneOf(lead?.agent ?? ask.by);
  useBoardTruth(board, askedAt);
  useCardGuards();
  const root = useRef<HTMLDivElement>(null);
  // With the keyboard up, the screen is what is seen above it, its footer at the bottom of that.
  const seen = useSeen();
  useKeptInSight(root, seen);
  useLayoutEffect(() => {
    // A second tap of the one that opened the screen must not answer it.
    markMoved();
    root.current?.focus({preventScroll: true});
  }, [id]);
  const {many, heading} = headingFor(item, board);
  const task = ask.task ? (board.state.tasks[ask.task] as {title?: string; url?: string | null} | undefined) : undefined;
  const work = lead ? lead.title : (task?.title ?? ask.task?.replace(/^task:/, ''));
  const url = lead ? lead.url : task?.url;
  const link = url && webUrl(url) ? url : undefined;
  const going = folded(item, mine);
  const isAnswered = !going && answer && !kept.isChanging && mine?.phase !== 'failed';
  const late = lateLine(mine);
  const shots = board.images?.[id] ?? [];

  return (
    <ManyRepos value={many}>
      <div ref={root} data-card={id} data-open={going || isAnswered ? undefined : ''} data-question="" tabIndex={-1} onKeyDown={cardKeys(item, kept, actions, pane)} style={{outline: 'none', ...(seen ? {position: 'fixed', insetInline: 0, top: seen.top, height: seen.height, zIndex: 1, background: 'var(--color-background-body)'} : {height: '100%'})}}>
        <Layout
          height="fill"
          header={
            <LayoutHeader padding={2}>
              <HStack gap={2} vAlign="center">
                <Button label="Inbox" variant="secondary" size="lg" icon={<Icon icon={ChevronLeft} />} onClick={toList} />
              </HStack>
            </LayoutHeader>
          }
          content={
            <LayoutContent padding={4}>
              <VStack gap={4}>
                {banner}
                <HStack gap={2} vAlign="start" hAlign="between" wrap="wrap">
                  <Heading level={2} accessibilityLevel={1}><span style={{overflowWrap: 'anywhere'}}><PlainWords text={heading} /></span></Heading>
                  <Blocks item={item} />
                </HStack>
                <HStack gap={1.5} vAlign="center" wrap="wrap">
                  <AskerMark item={item} board={board} />
                  <AgentLink agent={ask.by} paneOf={paneOf} />
                  <Text type="supporting" color="secondary" hasTabularNumbers>{`asks you, ${spelled(ask.since, Date.now() + skew)} ago`}</Text>
                  {lead && lead.agent !== ask.by && (
                    <>
                      <Text type="supporting" color="secondary">Lead</Text>
                      <AgentLink agent={lead.agent} paneOf={paneOf} />
                    </>
                  )}
                </HStack>
                <ForGoal item={item} />
                {isShort(ask.question) ? <QuestionLinks text={ask.question} /> : <QuestionBody text={ask.question} />}
                <Context text={ask.context} question={ask.question} />
                <AskerListed item={item} />
                {shots.map(name => (
                  <Shot key={name} ask={id} name={name} token={token} />
                ))}
                {(link || (work && work !== heading)) && (
                  <Card padding={3}>
                    <VStack gap={0.5}>
                      {work && work !== heading && <Text weight="medium" wordBreak="break-word">{work}</Text>}
                      {link && (
                        <ExtLink href={link} tooltip={link}>
                          {lead?.reference ?? refLabel(link)}
                        </ExtLink>
                      )}
                    </VStack>
                  </Card>
                )}
                {answer && kept.isChanging && (
                  <HStack gap={2} vAlign="center" wrap="wrap">
                    <Text type="supporting" color="secondary">Changing your answer: the asker gets a new tell saying it replaces the last one.</Text>
                    <Button label="Keep it" variant="ghost" onClick={() => setCard(id, {isChanging: false, note: undefined})} />
                  </HStack>
                )}
                {item.gone && !answer && <GoneNote gone={item.gone} board={board} />}
                <WhyYou item={item} />
              </VStack>
            </LayoutContent>
          }
          footer={
            <LayoutFooter hasDivider padding={3}>
              {/* Many or long options scroll here; the question stays on the screen. The 4 px each way is room for a field's focus ring, which the scroll box would clip. */}
              <div style={{maxHeight: seen ? seen.height * 0.55 : '55dvh', overflowY: 'auto', margin: -4, padding: 4}}>
                <VStack gap={2}>
                  {late && <Text wordBreak="break-word">{late}</Text>}
                  {mine?.phase === 'failed' && <FailedPress item={item} mine={mine} actions={actions} />}
                  {going ? (
                    <OnTheWay item={item} mine={mine} skew={skew} answer={going} />
                  ) : isAnswered ? (
                    <Answered item={item} mine={mine} onChange={() => setCard(id, {isChanging: true})} />
                  ) : (
                    <AnswerCard item={item} kept={kept} actions={actions} />
                  )}
                </VStack>
              </div>
            </LayoutFooter>
          }
        />
      </div>
    </ManyRepos>
  );
}
