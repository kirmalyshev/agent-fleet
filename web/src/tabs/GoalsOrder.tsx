// "In order" (#2576): the goals as the queues take them, each with what nobody has begun. The hub
// sorts and says what an arrow may do; an arrow names the row it goes past, and this page no order.
import {useLayoutEffect, useRef, useState} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Banner} from '@astryxdesign/core/Banner';
import {Button} from '@astryxdesign/core/Button';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {Icon} from '@astryxdesign/core/Icon';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import {ArrowDown, ArrowUp, Pin} from 'lucide-react';
import {AgentLink} from '../agentLink.tsx';
import {pressId} from '../answers.ts';
import type {GoalRow, GoalsOrder as Order, Holds as Held, OrderedGoal, SameWaits} from '../goals.ts';
import {postPress, type PressBody} from '../goalsPress.ts';
import {goalAddress, matches, short} from '../goalsView.ts';
import {taskAddress} from '../taskView.ts';
import {Dim, TALL} from './goalParts.tsx';
import {needsPerson, type Need} from '../needs.ts';
import {ofGoal, outsideLine, stands, taskWords, withSteps} from '../orderWords.ts';
import {Folder, Group, LINE, OpenWork, Outside} from './OrderGroups.tsx';
import {Bar} from './Way.tsx';

/** The width of a goal's arrow: what is under its name begins there. */
const INDENT = 26;

/** One arrow press: the row, which way, and the row drawn beside it there. */
type Move = {id: string; isTask: boolean; up: boolean; past: string};

const Pinned = () => (
  <span role="img" aria-label="placed by you" title="placed by you" style={{display: 'inline-flex', verticalAlign: 'middle', marginInlineStart: 6}}>
    <Icon icon={Pin} size="sm" color="secondary" />
  </span>
);

function Arrows({id, name, up, down, isWaiting, onMove}: {id: string; name: string; up?: Move; down?: Move; /** A press is on its way: another one is not taken. */ isWaiting: boolean; onMove: (move: Move) => void}) {
  const {isMobile} = useAppShellMobile();
  const arrow = (move: Move | undefined, isUp: boolean) =>
    move ? (
      <span data-move={`${isUp ? 'up' : 'down'} ${id}`}>
        {/* Not disabled while a press is on its way: a disabled button loses the focus. */}
        <Button size={isMobile ? 'lg' : 'sm'} variant="ghost" isIconOnly style={isMobile ? {minHeight: 44, minWidth: 44} : undefined} aria-disabled={isWaiting || undefined} label={`Move ${name} ${isUp ? 'up' : 'down'}`} icon={<Icon icon={isUp ? ArrowUp : ArrowDown} />} onClick={() => onMove(move)} />
      </span>
    ) : (
      <span style={{width: isMobile ? 44 : 28}} />
    );
  return (
    <span style={{display: 'inline-flex', flexShrink: 0, gap: 4, ...(isWaiting && {opacity: 0.4})}}>
      {arrow(up, true)}
      {arrow(down, false)}
    </span>
  );
}

/** A goal's line for what needs the person: it leads to the top, where the button is. What has no
 *  card there (`steps`) is only said. */
function NeedsLine({needs, steps, onNeed}: {needs: Need[]; steps: string[]; onNeed: (key: string) => void}) {
  const {isMobile} = useAppShellMobile();
  const [first] = needs;
  const more = needs.length + steps.length - 1;
  const line = (
    <Text display="block" wordBreak="break-word" maxLines={2}>
      <span style={{color: 'var(--color-text-orange)', fontWeight: 600}}>Needs you: </span>
      {`${first?.ask ?? steps[0]}${more ? ` (and ${more} more)` : ''}`}
    </Text>
  );
  if (!first) return line;
  return <Link href="#goals/order" color="primary" style={isMobile ? TALL : undefined} onClick={event => (event.preventDefault(), onNeed(first.key))}>{line}</Link>;
}

function Stands({holds, now}: {holds: Held; now: number}) {
  const {tone, head, rest} = stands(holds, now);
  return (
    <Text display="block" color="secondary" wordBreak="break-word" maxLines={3}>
      <span style={{fontWeight: 600, color: tone === 'moves' ? 'var(--color-text-green)' : undefined}}>{head}</span>
      {rest}
    </Text>
  );
}

type GoalProps = {
  /** What of it needs the person. */
  needs: Need[];
  onNeed: (key: string) => void;
  now: number;
  token: string;
  skew: number;
  /** The same goal's row in the lists: its bar and its line. */
  row?: GoalRow;
  goal: OrderedGoal;
  /** Of this goal alone. */
  outside: SameWaits[];
  number: number;
  /** The goals drawn beside it. */
  before?: string;
  after?: string;
  /** The order has goals of more than one project. */
  hasProject: boolean;
  isChanging: boolean;
  isWaiting: boolean;
  isOpen: boolean;
  onToggle: () => void;
  onMove: (move: Move) => void;
};

function OneGoal({needs, onNeed, now, token, skew, row, goal, outside, number, before, after, hasProject, isChanging, isWaiting, isOpen, onToggle, onMove}: GoalProps) {
  const {isMobile} = useAppShellMobile();
  const name = goal.name ?? goal.text;
  const steps = goal.steps ?? [];
  const goalMove = (up: boolean, past?: string): Move | undefined => (past ? {id: goal.id, isTask: false, up, past} : undefined);
  const needsYou = needs.length + steps.length > 0;
  // What waits for the person is said above, in its own words; here stands what goes on beside it.
  const isAbove = steps.length > 0 || (row?.holds?.line === 'operator' && (needsYou || goal.beside));
  const holds = isAbove ? goal.beside : row?.holds;
  const bar = <Bar way={row?.way && withSteps(row.way, steps.length)} isHeldGrey width={isMobile ? '100%' : undefined} />;
  const end = {paddingInlineStart: INDENT, paddingInlineEnd: isMobile ? 0 : 64} as const;
  return (
    <div data-goal={goal.id} style={{borderBlockStart: LINE, paddingBlock: 14}}>
      <div style={{display: 'flex', alignItems: 'flex-start', gap: 10}}>
        <div style={{flex: 1, minWidth: 0, display: 'flex', flexDirection: 'column', gap: 4}}>
          <Folder isOpen={isOpen} onToggle={onToggle}>
            <Text type="large" weight="semibold" wordBreak="break-word"><span style={{color: 'var(--color-text-secondary)'}}>{number}</span>{` ${name}`}</Text>
            {goal.person && <Pinned />}
          </Folder>
          <div style={{paddingInlineStart: INDENT, display: 'flex', flexDirection: 'column', gap: 4}}>
            {needsYou && <NeedsLine needs={needs} steps={steps} onNeed={onNeed} />}
            {holds && <Stands holds={holds} now={now} />}
            {outside.length > 0 && <Text display="block" color="secondary" wordBreak="break-word" maxLines={3}><span style={{fontWeight: 600}}>Waits outside the fleet: </span>{outsideLine(outside, now)}</Text>}
            {isMobile && bar}
            {(isOpen || hasProject) && (
              <div>
                {hasProject && <><Token size="sm" label={goal.project} />{' '}</>}
                {isOpen && (
                  <>
                    {goal.lead ? <><Text type="supporting" color="secondary">Led by </Text><AgentLink agent={goal.lead.agent} name={short(goal.lead.agent)} type="supporting" color="secondary" /></> : <Text type="supporting" color="secondary">Nobody leads it yet</Text>}
                    {goal.lead?.gone && <Text type="supporting" color="secondary">, who is gone</Text>}
                    <Text type="supporting" color="secondary">{' · '}</Text>
                    <Link href={goalAddress(goal.id)} type="supporting" color="secondary" hasUnderline style={isMobile ? TALL : undefined}>About this goal</Link>
                  </>
                )}
              </div>
            )}
          </div>
        </div>
        {!isMobile && <div style={{paddingBlockStart: 5, minWidth: 224}}>{bar}</div>}
        {isChanging && <Arrows isWaiting={isWaiting} id={goal.id} name={name} up={goal.up ? goalMove(true, before) : undefined} down={goal.down ? goalMove(false, after) : undefined} onMove={onMove} />}
      </div>
      {isOpen && (
        <div style={{...end, ...(isMobile && {paddingInlineStart: 0}), paddingBlock: '18px 6px', display: 'flex', flexDirection: 'column', gap: 24}}>
          <OpenWork goal={goal} asked={new Set(needs.flatMap(n => (n.is === 'question' && n.item.ask.task) || []))} outside={outside} token={token} skew={skew} now={now} />
          {goal.free.length > 0 && (
            <Group title="Not started, in this order" n={goal.free.length}>
              <div role="list" aria-label={`Not started, ${name}`}>
                {goal.free.map((t, i) => {
                  const move = (up: boolean, past?: {id: string}): Move | undefined => (past ? {id: t.id, isTask: true, up, past: past.id} : undefined);
                  const next = i === 0 && goal.next ? <Dim>{`next for ${short(goal.next)}`}</Dim> : null;
                  return (
                    <div role="listitem" key={t.id} style={{borderBlockStart: LINE, display: 'flex', alignItems: 'center', gap: 8, paddingBlock: isMobile ? 3 : 8, minHeight: isMobile ? 44 : undefined}}>
                      <span style={{width: 18, textAlign: 'end', flexShrink: 0}}>
                        <Text type="supporting" color="secondary">{i + 1}</Text>
                      </span>
                      <div style={{flex: 1, minWidth: 0}}>
                        <Link href={taskAddress(t.id)} color="primary" style={isMobile ? TALL : undefined}><Text wordBreak="break-word">{t.title}</Text></Link>
                        {t.person && <Pinned />}
                        {isMobile && next}
                      </div>
                      {!isMobile && next}
                      {isChanging && <Arrows isWaiting={isWaiting} id={t.id} name={t.title} up={move(true, goal.free[i - 1])} down={move(false, goal.free[i + 1])} onMove={onMove} />}
                    </div>
                  );
                })}
              </div>
            </Group>
          )}
        </div>
      )}
    </div>
  );
}

export function GoalsOrder({needs, onNeed, order, rows, filter, token, now, skew}: {needs: Need[]; onNeed: (key: string) => void; rows: GoalRow[]; order: Order; filter: string; token: string; now: number; skew: number}) {
  const {isMobile} = useAppShellMobile();
  const [isAsked, setAsked] = useState(false);
  /** As the person left each goal. */
  const [opened, setOpened] = useState<Readonly<Record<string, boolean>>>({});
  const [refused, setRefused] = useState('');
  // The order as drawn: a press is on its way until the hub's answer changes it.
  const drawn = order.goals.map(g => [g.id, ...g.free.map(t => t.id)].join(' ')).join('|');
  const sent = useRef<{on: string; move: Move} | null>(null);
  /** `drawn` as it was at the press on its way: the arrows show that they take none. */
  const [waitsOn, setWaitsOn] = useState<string | null>(null);
  const box = useRef<HTMLDivElement>(null);
  /** The newest press: a refusal of an older one says nothing. */
  const latest = useRef('');

  const onMove = async (move: Move) => {
    if (sent.current?.on === drawn) return;
    const mine = (sent.current = {on: drawn, move});
    const press = (latest.current = pressId());
    setRefused('');
    setWaitsOn(drawn);
    const body: PressBody = {do: 'place', ...(move.isTask ? {task: move.id} : {goal: move.id}), ...(move.up && {up: true}), past: move.past};
    const reply = await postPress(token, {...body, press} as Parameters<typeof postPress>[1]);
    // Said also where the new order came first: that is how a press on an old picture is refused.
    if (reply.ok || latest.current !== press) return;
    if (sent.current === mine) {
      sent.current = null;
      setWaitsOn(null);
    }
    setRefused(reply.error);
  };

  // The focus stays on the arrow of the row that moved; on its other one where this one is gone.
  // Not where the person has gone elsewhere since the press.
  useLayoutEffect(() => {
    const was = sent.current;
    if (!was || was.on === drawn) return;
    sent.current = null;
    setWaitsOn(null);
    const {id, up} = was.move;
    requestAnimationFrame(() => {
      const find = (way: string) => box.current?.querySelector<HTMLElement>(`[data-move="${CSS.escape(`${way} ${id}`)}"] button`);
      const active = document.activeElement;
      if (active && active !== document.body && !box.current?.contains(active)) return;
      (find(up ? 'up' : 'down') ?? find(up ? 'down' : 'up'))?.focus();
    });
  }, [drawn]);

  // Under a filter the row beside is not the one the order has there: no arrow.
  const isFiltered = !!filter.trim();
  const isChanging = !isFiltered && (!isMobile || isAsked);
  const outside = order.outside ?? [];
  const saysGoal = (g: OrderedGoal) => matches(filter, g.name, g.text, g.project, g.lead && short(g.lead.agent));
  const shown = order.goals
    .map((goal, at) => ({goal, at}))
    .filter(({goal: g}) => saysGoal(g) || matches(filter, ...taskWords(g, outside)));
  // What the filter found in a closed goal would not be seen.
  const isOpen = (g: OrderedGoal) => opened[g.id] ?? (isFiltered && !saysGoal(g));
  const hasProject = new Set(order.goals.map(g => g.project)).size > 1;
  if (!order.goals.length) return <EmptyState headingLevel={2} isCompact title="No goal in the order" description="A goal has a place once you said yes to it." />;
  if (!shown.length) return <EmptyState headingLevel={2} isCompact title="Nothing matches the filter" description="Clear the filter to see everything." />;
  return (
    <div ref={box}>
      <VStack gap={3}>
        {refused && <Banner status="error" title={`Not moved: ${refused}`} />}
        {!isFiltered && <Outside outside={outside} token={token} skew={skew} now={now} />}
        {isMobile && !isFiltered && (
          <HStack>
            <Button size="lg" variant="secondary" label={isAsked ? 'Done' : 'Change order'} style={{minHeight: 44}} onClick={() => setAsked(!isAsked)} />
          </HStack>
        )}
        <div>
          {shown.map(({goal, at}) => (
          <OneGoal
            key={goal.id}
            needs={needs.filter(n => n.goal?.id === goal.id && needsPerson(n))}
            onNeed={onNeed}
            now={now}
            row={rows.find(r => r.id === goal.id)}
            goal={goal}
            outside={ofGoal(outside, goal.id)}
            hasProject={hasProject}
            token={token}
            skew={skew}
            number={at + 1}
            before={order.goals[at - 1]?.id}
            after={order.goals[at + 1]?.id}
            isChanging={isChanging}
            isWaiting={waitsOn === drawn}
            isOpen={isOpen(goal)}
            onToggle={() => setOpened({...opened, [goal.id]: !isOpen(goal)})}
            onMove={move => void onMove(move)}
          />
          ))}
        </div>
      </VStack>
    </div>
  );
}
