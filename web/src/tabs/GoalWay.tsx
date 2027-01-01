// "Where it stands" (#2918): the goal's tasks on the way from done to reached, once. The arrows
// mean only that way, never an order among the tasks.
import {useEffect, useRef, useState, type CSSProperties, type ReactNode} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Card} from '@astryxdesign/core/Card';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {Heading, Text} from '@astryxdesign/core/Text';
import {AgentLink} from '../agentLink.tsx';
import type {Board} from '../board.ts';
import {ExtLink} from '../ExtLink.tsx';
import type {GoalPage, GoalTask} from '../goals.ts';
import {ago, day, plural, short} from '../goalsView.ts';
import type {Mark} from '../StateMark.tsx';
import {useGrowing} from '../useGrowing.ts';
import {TaskGoal} from './GoalActs.tsx';
import {Dim, PullLink, Shape, TALL, Title, Words, Yellow} from './goalParts.tsx';

type Kind = 'done' | 'yours' | 'working' | 'held' | 'todo';
const MARKS: Record<Kind, [Mark, string]> = {done: ['done', 'Done'], yours: ['asking', 'Waits for you'], working: ['working', 'In work'], held: ['stuck', 'Held'], todo: ['idle', 'Not started']};
const HUES: Record<Kind, string> = {done: 'var(--color-text-green)', working: 'var(--color-text-primary)', yours: 'var(--color-text-orange)', held: 'var(--color-text-orange)', todo: 'var(--color-text-secondary)'};
/** The order the bar is read in. */
const BAR: Kind[] = ['done', 'working', 'yours', 'held', 'todo'];
/** How many show before "n more"; what holds the goal shows whole. */
const CAP: Partial<Record<Kind, number>> = {done: 3, working: 3, todo: 3};
/** The names a task says before "n more". */
const NAMES = 3;

/** The tasks a question or a wait of yours is about, and its words. */
function yoursOf(goal: GoalPage, board: Board): Map<string, string> {
  const found = new Map<string, string>();
  for (const t of goal.tasks) {
    if (t.kind === 'done') continue;
    // An older hub names no task in `holds`: the address, else the words.
    const about = ({holds}: GoalPage['asks'][number]) => holds && (holds.task ? holds.task === t.id : holds.url ? holds.url === t.url : holds.title === t.title);
    const item = goal.asks.filter(about).map(a => board.inbox?.find(i => i.id === a.id)).find(i => i && !i.answer);
    const wait = goal.forYou.find(w => w.pr && w.pr.url === t.pr?.url);
    if (item) found.set(t.id, `your choice: ${item.ask.question}`);
    else if (wait) found.set(t.id, wait.what);
  }
  return found;
}

/** Each task once, where it stands. The top, the counts and the map read this one grouping. */
export function grouped(goal: GoalPage, board: Board) {
  const yours = yoursOf(goal, board);
  const {tasks} = goal;
  const of: Record<Kind, GoalTask[]> = {
    done: tasks.filter(t => t.kind === 'done'),
    yours: tasks.filter(t => yours.has(t.id)),
    working: tasks.filter(t => t.kind === 'working' && !yours.has(t.id)),
    held: tasks.filter(t => t.kind === 'blocked' && !yours.has(t.id)),
    todo: tasks.filter(t => t.kind === 'todo' && !yours.has(t.id)),
  };
  return {of, yours};
}

function Agents({agents}: {agents: NonNullable<GoalTask['agents']>}) {
  const [isAll, setAll] = useState(false);
  const shown = isAll || agents.length <= NAMES ? agents : agents.slice(0, NAMES);
  const {isMobile} = useAppShellMobile();
  const tall = isMobile ? TALL : undefined;
  const first = useRef<HTMLSpanElement>(null);
  // The press is gone with "n more": the focus goes to the first name it showed.
  useEffect(() => {
    if (isAll) (first.current?.querySelector('a') ?? first.current)?.focus();
  }, [isAll]);
  return (
    <HStack gap={2} vAlign="center" wrap="wrap">
      {shown.map((a, i) => (
        <span key={a.agent} ref={i === NAMES ? first : undefined} tabIndex={i === NAMES ? -1 : undefined}><AgentLink agent={a.agent} name={short(a.agent)} type="supporting" style={tall} /></span>
      ))}
      {agents.length > shown.length && <Link type="supporting" hasUnderline href="#goals" style={tall} onClick={event => (event.preventDefault(), setAll(true))}>{`${agents.length - shown.length} more`}</Link>}
    </HStack>
  );
}

function Row({t, kind, why, menu}: {t: GoalTask; kind: Kind; why?: string; menu?: ReactNode}) {
  const {isMobile} = useAppShellMobile();
  const [mark, says] = MARKS[kind];
  const tall = isMobile ? TALL : undefined;
  return (
    <li tabIndex={-1} style={{display: 'flex', gap: 'var(--spacing-2)', alignItems: 'flex-start'}}>
      <Shape state={mark} label={says} />
      <StackItem size="fill" style={{minWidth: 0}}>
        <VStack gap={0.5}>
          <Words>{t.title}</Words>
          {why && <Dim>{why}</Dim>}
          {t.agents?.length ? <Agents agents={t.agents} /> : null}
          {(t.url || t.pr) && (
            <HStack gap={3} vAlign="center" wrap="wrap">
              {t.url && t.ref && <ExtLink href={t.url} type="supporting" style={tall}>{t.ref.slice(t.ref.indexOf('#'))}</ExtLink>}
              {t.pr && (isMobile ? <ExtLink href={t.pr.url} style={TALL}>{`PR #${t.pr.number}`}</ExtLink> : <PullLink pr={t.pr} />)}
            </HStack>
          )}
          {t.pr?.says && <Dim>{t.pr.says}</Dim>}
        </VStack>
      </StackItem>
      {menu}
    </li>
  );
}

const LIST: CSSProperties = {margin: 0, padding: 0, listStyle: 'none', display: 'flex', flexDirection: 'column', gap: 'var(--spacing-3)'};

function Tasks({of, kind, row}: {of: GoalTask[]; kind: Kind; row: (t: GoalTask, kind: Kind) => ReactNode}) {
  const [isAll, setAll] = useState(false);
  const cap = CAP[kind];
  const held = !isAll && cap !== undefined && of.length > cap ? of.slice(0, cap) : of;
  const drawn = useGrowing(held.length);
  const {isMobile} = useAppShellMobile();
  const list = useRef<HTMLUListElement>(null);
  // The press is gone with "n more": the focus goes to the first row it showed.
  useEffect(() => {
    if (isAll && cap !== undefined) (list.current?.children[cap] as HTMLElement | undefined)?.focus();
  }, [isAll, cap]);
  return (
    <VStack gap={2}>
      <ul ref={list} style={LIST}>{held.slice(0, drawn).map(t => row(t, kind))}</ul>
      {of.length > held.length && <Link type="supporting" hasUnderline href="#goals" style={isMobile ? TALL : undefined} onClick={event => (event.preventDefault(), setAll(true))}>{`${of.length - held.length} more`}</Link>}
    </VStack>
  );
}

const head = (text: string, hue?: string) => (
  <Heading level={4} accessibilityLevel={3}>
    <span style={hue ? {color: hue} : undefined}>{text}</span>
  </Heading>
);

/** `under`: the goal the tasks can be moved from, where it has not ended. */
export function GoalWay({goal, board, now, under, token}: {goal: GoalPage; board: Board; now: number; under?: string; token: string}) {
  // Why there is no task, where the goal's stages are why (#3035): a pause, else no yes yet.
  const at = goal.course?.at.stage;
  const held =
    goal.course?.state === 'paused' ? 'Paused: no new tasks.'
    : at === 'placed' || at === 'interview' || at === 'summary' ? 'Tasks come after your yes.'
    : undefined;
  const {isMobile} = useAppShellMobile();
  const [isDone, setDone] = useState(false);
  const {counts, tasks, words, lead} = goal;
  const {of, yours} = grouped(goal, board);
  const others = board.goals!.rows.filter(r => r.id !== under);
  const row = (t: GoalTask, kind: Kind) => (
    <Row key={t.id} t={t} kind={kind} why={kind === 'yours' ? yours.get(t.id) : t.why} menu={under && t.kind !== 'done' ? <TaskGoal task={t} goals={others} token={token} /> : undefined} />
  );
  const said = [
    `${counts.done} of ${counts.all} tasks done`,
    of.yours.length ? `${of.yours.length} ${of.yours.length === 1 ? 'waits' : 'wait'} for you` : '',
    of.working.length ? `${of.working.length} in work` : '',
    of.held.length ? `${of.held.length} held` : '',
    of.todo.length ? `${of.todo.length} not started` : '',
    counts.stillDays ? '' : `moved ${ago(counts.moved, now)}`,
  ].filter(Boolean).join(' · ');
  const box = (key: string, children: ReactNode, style?: CSSProperties) => (
    <div key={key} data-box={key} style={{border: '1px solid var(--color-border)', background: 'var(--color-background-card)', padding: 'var(--spacing-3) var(--spacing-4)', minWidth: 0, ...style}}>
      <VStack gap={3}>{children}</VStack>
    </div>
  );
  const boxes: ReactNode[] = [];
  if (of.done.length) {
    boxes.push(box('done', isMobile && !isDone ? (
      <Link hasUnderline={false} color="primary" href="#goals" aria-expanded={false} style={TALL} onClick={event => (event.preventDefault(), setDone(true))}>{`Done ${of.done.length} ›`}</Link>
    ) : (
      <>
        {head(`Done ${of.done.length}`)}
        <Tasks of={of.done} kind="done" row={row} />
      </>
    )));
  }
  const middle = (['yours', 'working', 'held'] as const).filter(kind => of[kind].length);
  // The whole goal stands still: something waits for you and nothing is in work.
  const isOnHold = (goal.phase === 'open' || goal.phase === 'closing') && (goal.forYou.length > 0 || of.yours.length > 0) && !of.working.length && of.done.length < tasks.length;
  const hasMiddle = middle.length > 0 || isOnHold;
  if (hasMiddle) {
    const hue = isOnHold || of.yours.length || of.held.length ? 'var(--color-text-orange)' : 'var(--color-text-green)';
    const groups = middle.map(kind => (
      <VStack key={kind} gap={2}>
        {head(`${MARKS[kind][1]} ${of[kind].length}`, kind === 'working' ? undefined : HUES[kind])}
        <Tasks of={of[kind]} kind={kind} row={row} />
      </VStack>
    ));
    const title = isOnHold ? <div key="hold">{head('The goal is on hold', 'var(--color-text-orange)')}</div> : null;
    boxes.push(box('now', [title, ...groups], {border: `2px solid ${hue}`, ...(isOnHold && {background: 'var(--color-background-orange)'})}));
  }
  if (of.todo.length) {
    boxes.push(box('todo', (
      <>
        {head(`Not started ${of.todo.length}`)}
        <Tasks of={of.todo} kind="todo" row={row} />
      </>
    )));
  }
  // An older hub dates no close.
  const closedAt = goal.phase === 'reached' ? goal.steps?.find(s => s.is === 'close')?.at : undefined;
  boxes.push(box('reached', goal.phase === 'dropped' ? head('Dropped') : (
    <>
      {head(goal.phase === 'reached' ? (closedAt ? `Reached ${day(closedAt)}` : 'Reached') : words.known ? 'Reached' : 'Your yes to close')}
      {goal.phase === 'reached' ? words.known && <Dim>{words.known}</Dim> : <Dim>{words.known ?? 'This goal has no “Reached when”.'}</Dim>}
    </>
  )));
  const arrow = (i: number) => <span key={`arrow ${i}`} aria-hidden="true" style={{alignSelf: 'center', textAlign: 'center', color: 'var(--color-text-secondary)'}}>{isMobile ? '↓' : '→'}</span>;
  const columns = boxes.map((_, i) => (hasMiddle && i === (of.done.length ? 1 : 0) ? 'minmax(0, 1.4fr)' : 'minmax(0, 1fr)')).join(' auto ');
  return (
    <VStack gap={2}>
      <HStack gap={3} vAlign="center" hAlign="between" wrap="wrap">
        <Title>Where it stands</Title>
        {tasks.length > 0 && <Text type="supporting" color="secondary">{said}</Text>}
      </HStack>
      {counts.stillDays ? <Yellow>{`Has not moved for ${plural(counts.stillDays, 'day')}.`}</Yellow> : null}
      <div data-tasks="" tabIndex={-1} style={{outline: 'none'}}>
        {tasks.length ? (
          <VStack gap={2}>
            <div aria-hidden="true" style={{display: 'flex', gap: tasks.length > 40 ? 1 : 3}}>
              {BAR.flatMap(kind => of[kind].map(t => <span key={t.id} style={{flex: 1, height: 10, background: HUES[kind]}} />))}
            </div>
            <div style={{display: 'grid', gridTemplateColumns: isMobile ? 'minmax(0, 1fr)' : columns, gap: 'var(--spacing-2)', alignItems: 'stretch'}}>
              {boxes.flatMap((b, i) => (i ? [arrow(i), b] : [b]))}
            </div>
          </VStack>
        ) : (
          <Card padding={0}>
            <EmptyState headingLevel={3} isCompact title={under ? 'No task yet' : 'No task'} description={under && (held ?? (lead ? `${short(lead.agent)} makes the tasks.` : 'The coordinator is choosing a lead. The lead makes the tasks.'))} />
          </Card>
        )}
      </div>
    </VStack>
  );
}
