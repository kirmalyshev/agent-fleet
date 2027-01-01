// "In order" (#2576): the goals as the queues take them, each with what nobody has begun. The hub
// sorts and says what an arrow may do; an arrow names the row it goes past, and this page no order.
import {useLayoutEffect, useRef, useState, type ReactNode} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Banner} from '@astryxdesign/core/Banner';
import {Button} from '@astryxdesign/core/Button';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {Icon} from '@astryxdesign/core/Icon';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import {ArrowDown, ArrowUp, ChevronDown, ChevronRight, Pin} from 'lucide-react';
import {AgentLink} from '../agentLink.tsx';
import {pressId} from '../answers.ts';
import type {GoalRow, GoalsOrder as Order, OrderedGoal} from '../goals.ts';
import {postPress, type PressBody} from '../goalsPress.ts';
import {goalAddress, matches, short} from '../goalsView.ts';
import {taskAddress} from '../taskView.ts';
import {Dim, Tagged, TALL} from './goalParts.tsx';
import {needsPerson, type Need} from '../needs.ts';
import {Bar, Holds} from './Way.tsx';

/** How many of a goal's rows show before "N more". */
const SHOWN = 5;

/** One arrow press: the row, which way, and the row drawn beside it there. */
type Move = {id: string; isTask: boolean; up: boolean; past: string};

const LINE = {borderBlockStart: '1px solid var(--color-border)'} as const;
// An arrow shows on the row under the pointer or with the focus. It keeps its place and its turn
// in the Tab order while it does not.
const HOVER = '.order-row .order-arrows{opacity:0}.order-row:hover .order-arrows,.order-row:focus-within .order-arrows{opacity:1}';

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
    // A computer's arrow is taller than its row's line: it takes no room of its own.
    <span className={isMobile ? undefined : 'order-arrows'} style={{display: 'inline-flex', flexShrink: 0, gap: 4, marginBlock: isMobile ? 0 : -4, ...(isWaiting && {opacity: 0.4})}}>
      {arrow(up, true)}
      {arrow(down, false)}
    </span>
  );
}

function Opener({isOpen, onToggle, children}: {isOpen: boolean; onToggle: () => void; children: ReactNode}) {
  const {isMobile} = useAppShellMobile();
  return (
    <Link type="supporting" color="secondary" hasUnderline={false} href="#goals/order" aria-expanded={isOpen} style={isMobile ? TALL : undefined} onClick={event => (event.preventDefault(), onToggle())}>
      <span style={{display: 'inline-flex', alignItems: 'center', gap: 4}}>
        {children}
        <Icon icon={isOpen ? ChevronDown : ChevronRight} size="sm" color="secondary" />
      </span>
    </Link>
  );
}

/** A goal's line for what needs the person: it leads to the top, where the button is. */
function NeedsLine({needs, onNeed}: {needs: Need[]; onNeed: (key: string) => void}) {
  const {isMobile} = useAppShellMobile();
  const [first] = needs;
  return (
    <Link href="#goals/order" color="primary" style={isMobile ? TALL : undefined} onClick={event => (event.preventDefault(), onNeed(first!.key))}>
      <Text display="block" wordBreak="break-word" maxLines={2}>
        <span style={{color: 'var(--color-text-orange)', fontWeight: 600}}>Needs you: </span>
        {`${first!.ask}${needs.length > 1 ? ` (and ${needs.length - 1} more)` : ''}`}
      </Text>
    </Link>
  );
}

function OneGoal({needs, onNeed, now, row, goal, number, before, after, isChanging, isWaiting, isMore, onMore, onMove}: {/** What of it needs the person. */ needs: Need[]; onNeed: (key: string) => void; now: number; /** The same goal's row in the lists: its bar and its line. */ row?: GoalRow; goal: OrderedGoal; number: number; /** The goals drawn beside it. */ before?: string; after?: string; isChanging: boolean; isWaiting: boolean; isMore: boolean; onMore: () => void; onMove: (move: Move) => void}) {
  const {isMobile} = useAppShellMobile();
  const [isBegun, setBegun] = useState(false);
  const blocked = goal.begun.filter(t => t.kind === 'blocked').length;
  const underWay = goal.begun.length - blocked;
  const said = [underWay && `${underWay} under way`, blocked && `${blocked} blocked`].filter(Boolean).join(', ');
  const goalMove = (up: boolean, past?: string): Move | undefined => (past ? {id: goal.id, isTask: false, up, past} : undefined);
  const free = isMore ? goal.free : goal.free.slice(0, SHOWN);
  return (
    <VStack gap={1}>
      <div className="order-row" style={{display: 'flex', alignItems: 'flex-start', gap: 8}}>
        <div style={{flex: 1, minWidth: 0}}>
          <Text weight="semibold" wordBreak="break-word">{`${number}. `}</Text>
          <Link href={goalAddress(goal.id)} color="primary"><Text weight="semibold" wordBreak="break-word">{goal.text}</Text></Link>{' '}
          <Token size="sm" label={goal.project} />{' '}
          {goal.lead ? <AgentLink agent={goal.lead.agent} name={short(goal.lead.agent)} type="supporting" color="secondary" /> : <Text type="supporting" color="secondary">Nobody yet</Text>}
          {goal.person && <Pinned />}
          {goal.lead?.gone && <Tagged label="Gone" />}
        </div>
        {isChanging && <Arrows isWaiting={isWaiting} id={goal.id} name={goal.text} up={goal.up ? goalMove(true, before) : undefined} down={goal.down ? goalMove(false, after) : undefined} onMove={onMove} />}
      </div>
      {needs.length > 0 && <NeedsLine needs={needs} onNeed={onNeed} />}
      {/* The hub's line of a goal that waits for the person says the same. */}
      {!(needs.length && row?.holds?.line === 'operator') && <Holds id={goal.id} holds={row?.holds} now={now} />}
      <HStack gap={3} vAlign="center" wrap="wrap">
        <Bar way={row?.way} />
        {said && <Opener isOpen={isBegun} onToggle={() => setBegun(!isBegun)}>{said}</Opener>}
      </HStack>
      {isBegun &&
        goal.begun.map(t => (
          <div key={t.id} style={{paddingInlineStart: 32}}>
            <Link href={taskAddress(t.id)} color="primary"><Text type="supporting" wordBreak="break-word">{t.title}</Text></Link>{' '}
            {t.agents?.map(a => <AgentLink key={a.agent} agent={a.agent} name={short(a.agent)} type="supporting" color="secondary" />)}
            {t.why && <Dim>{t.why}</Dim>}
          </div>
        ))}
      <div role="list" aria-label={`Not started, ${goal.text}`}>
        {free.map((t, i) => {
          const move = (up: boolean, past?: {id: string}): Move | undefined => (past ? {id: t.id, isTask: true, up, past: past.id} : undefined);
          const next = i === 0 && goal.next ? <Dim>{`next for ${short(goal.next)}`}</Dim> : null;
          return (
            <div role="listitem" key={t.id} className="order-row" style={{...LINE, display: 'flex', alignItems: 'center', gap: 8, paddingBlock: isMobile ? 3 : 6, minHeight: isMobile ? 44 : 34}}>
              <span style={{width: 24, textAlign: 'end', flexShrink: 0}}>
                <Text type="supporting" color="secondary">{i + 1}</Text>
              </span>
              <div style={{flex: 1, minWidth: 0}}>
                <Link href={taskAddress(t.id)} color="primary"><Text wordBreak="break-word">{t.title}</Text></Link>
                {t.person && <Pinned />}
                {isMobile && next}
              </div>
              {!isMobile && <div style={{width: 200, flexShrink: 0}}>{next}</div>}
              {isChanging ? <Arrows isWaiting={isWaiting} id={t.id} name={t.title} up={move(true, goal.free[i - 1])} down={move(false, goal.free[i + 1])} onMove={onMove} /> : !isMobile && <span style={{width: 60, flexShrink: 0}} />}
            </div>
          );
        })}
      </div>
      {goal.free.length > SHOWN && (
        <HStack style={{...LINE, paddingInlineStart: 32}}>
          <Opener isOpen={isMore} onToggle={onMore}>{isMore ? 'Fewer' : `${goal.free.length - SHOWN} more`}</Opener>
        </HStack>
      )}
    </VStack>
  );
}

export function GoalsOrder({needs, onNeed, order, rows, filter, token, now}: {needs: Need[]; onNeed: (key: string) => void; rows: GoalRow[]; order: Order; filter: string; token: string; now: number}) {
  const {isMobile} = useAppShellMobile();
  const [isAsked, setAsked] = useState(false);
  const [more, setMore] = useState<ReadonlySet<string>>(new Set());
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
    const {id, up, isTask} = was.move;
    const hidden = isTask && order.goals.find(g => g.free.findIndex(t => t.id === id) >= SHOWN);
    if (hidden && !more.has(hidden.id)) setMore(new Set(more).add(hidden.id));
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
  const shown = order.goals
    .map((goal, at) => ({goal, at}))
    .filter(({goal: g}) => matches(filter, g.text, g.project, g.lead && short(g.lead.agent), ...g.free.map(t => t.title)));
  if (!order.goals.length) return <EmptyState headingLevel={2} isCompact title="No goal in the order" description="A goal has a place once you said yes to it." />;
  if (!shown.length) return <EmptyState headingLevel={2} isCompact title="Nothing matches the filter" description="Clear the filter to see everything." />;
  return (
    <div ref={box}>
      <style>{HOVER}</style>
      <VStack gap={5}>
        {isMobile && !isFiltered && (
          <HStack>
            <Button size="lg" variant="secondary" label={isAsked ? 'Done' : 'Change order'} style={{minHeight: 44}} onClick={() => setAsked(!isAsked)} />
          </HStack>
        )}
        {refused && <Banner status="error" title={`Not moved: ${refused}`} />}
        {shown.map(({goal, at}) => (
          <OneGoal
            key={goal.id}
            needs={needs.filter(n => n.goal?.id === goal.id && needsPerson(n))}
            onNeed={onNeed}
            now={now}
            row={rows.find(r => r.id === goal.id)}
            goal={goal}
            number={at + 1}
            before={order.goals[at - 1]?.id}
            after={order.goals[at + 1]?.id}
            isChanging={isChanging}
            isWaiting={waitsOn === drawn}
            isMore={more.has(goal.id)}
            onMore={() => {
              const next = new Set(more);
              if (!next.delete(goal.id)) next.add(goal.id);
              setMore(next);
            }}
            onMove={move => void onMove(move)}
          />
        ))}
      </VStack>
    </div>
  );
}
