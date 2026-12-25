// The Goals tab (#2130): the goals by project and by lead, and one goal. The hub counts and
// decides (`goals.ts`); this draws it.
import {useEffect, useRef, useState, type ReactNode} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {Divider} from '@astryxdesign/core/Divider';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {Icon} from '@astryxdesign/core/Icon';
import {IconButton} from '@astryxdesign/core/IconButton';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {List, ListItem} from '@astryxdesign/core/List';
import {SegmentedControl, SegmentedControlItem} from '@astryxdesign/core/SegmentedControl';
import {Skeleton} from '@astryxdesign/core/Skeleton';
import {Heading, Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import {ChevronRight, ChevronDown, ChevronLeft, ChevronUp, Plus} from 'lucide-react';
import type {Board} from '../board.ts';
import {ExtLink} from '../ExtLink.tsx';
import {GOAL_PATHS, type Decision, type GoalMark, type GoalPage, type GoalRow, type GoalsBoard, type GoalTask, type Lead, type Pull} from '../goals.ts';
import {ago, brief, day, dayTime, goalAddress, headed, matches, plural, route, short} from '../goalsView.ts';
import {usePanes} from '../OpenPane.tsx';
import {Page} from '../Page.tsx';
import {openStartNew, TitleStart} from '../StartNew.tsx';
import {markOf, StateMark, type Mark} from '../StateMark.tsx';
import {isSettled, useAsked} from '../useAsked.ts';
import {useGrowing} from '../useGrowing.ts';
import {Sheet, type Column} from './Sheet.tsx';
import type {TabProps} from './tab.ts';

const SAYS: Record<GoalMark, string> = {asking: 'waits for you', working: 'in work', stuck: 'blocked', idle: 'nobody works on it', none: 'no task yet'};
/** The goal opened last: coming Back, the focus returns to it. */
let opened: string | null = null;

type Agents = Record<string, {state?: string; since?: string}>;
const agentsOf = (board: Board) => board.state.agents as Agents;

/** Every mark as wide as the others: the working one is smaller, and the text beside it would jump. */
const Shape = (p: {state: Mark; label: string}) => (
  <span style={{display: 'inline-flex', justifyContent: 'center', flexShrink: 0, width: 'var(--spacing-4)'}}>
    <StateMark {...p} />
  </span>
);
const Dim = ({children}: {children: ReactNode}) => <Text type="supporting" color="secondary" display="block" wordBreak="break-word">{children}</Text>;
const Yellow = ({children}: {children: string}) => <Text type="supporting" display="block"><span style={{color: 'var(--color-text-yellow)'}}>{children}</span></Text>;
const Tagged = ({label}: {label: string}) => <HStack><Token size="sm" color="yellow" label={label} /></HStack>;
const AgentName = ({agent, to, isGone, isStrong}: {agent: string; to: string | null; isGone?: boolean; isStrong?: boolean}) => {
  const name = <Text type="code" weight={isStrong ? 'semibold' : undefined} color={isGone ? 'secondary' : undefined} wordBreak="break-word">{short(agent)}</Text>;
  return to ? <Link href={to}>{name}</Link> : name;
};

/** What a row says of the lead's words: one line, the older version first. */
function note({behind, notLooked}: GoalRow): string | null {
  if (behind) return `works to version ${behind.works}, version ${behind.current} is current`;
  return notLooked ? `${plural(notLooked.tasks, 'task')} not looked at since version ${notLooked.since}` : null;
}
const waitsSays = ({waits}: GoalRow) => (!waits?.n ? '' : waits.ask === 'close' ? 'Close it?' : waits.ask === 'change' ? 'Change it?' : String(waits.n));

type Paneof = (agent: string) => string | null;

function LeadCell({lead, noteLine, paneOf, now}: {lead?: Lead; noteLine: string | null; paneOf: Paneof; now: number}) {
  if (!lead) return <Tagged label="Nobody yet" />;
  return (
    <VStack gap={0.5}>
      <AgentName agent={lead.agent} to={lead.goneSince ? null : paneOf(lead.agent)} isGone={!!lead.goneSince} />
      {lead.goneSince ? <Tagged label={`Gone for ${brief(lead.goneSince, now)}`} /> : noteLine && <Yellow>{noteLine}</Yellow>}
    </VStack>
  );
}

const Moved = ({row, now}: {row: GoalRow; now: number}) =>
  row.stillDays ? <Token size="sm" color="yellow" label={`${row.stillDays} days ago`} /> : <Text color="secondary" hasTabularNumbers textWrap="nowrap">{ago(row.moved, now)}</Text>;

/** A goal's words, the link to it, cut after two lines in a table. */
function GoalLink({row}: {row: Pick<GoalRow, 'id' | 'text' | 'mark'>}) {
  return (
    <HStack gap={2} vAlign="start">
      <span style={{paddingTop: 'var(--spacing-0-5)'}}><Shape state={row.mark} label={SAYS[row.mark]} /></span>
      <StackItem size="fill" style={{minWidth: 0}}>
        <Link href={goalAddress(row.id)} color="primary">
          <Text display="block" weight="medium" maxLines={2} wordBreak="break-word">{row.text}</Text>
        </Link>
      </StackItem>
    </HStack>
  );
}

const numbers = <T,>(row: (item: T) => GoalRow | undefined, now: number): Column<T & {key: string}>[] => [
  {key: 'waits', header: 'Waits for you', width: 120, isFixed: true, end: true, cell: item => <Text weight="semibold"><span style={{color: 'var(--color-text-orange)'}}>{row(item) ? waitsSays(row(item)!) : ''}</span></Text>},
  {key: 'done', header: 'Tasks done', width: 104, isFixed: true, end: true, cell: item => {
    const r = row(item);
    return r && (r.tasks.all ? <Text hasTabularNumbers>{`${r.tasks.done} of ${r.tasks.all}`}</Text> : <Text color="secondary">No task yet</Text>);
  }},
  {key: 'blocked', header: 'Blocked', width: 80, isFixed: true, end: true, cell: item => <Text hasTabularNumbers>{row(item)?.tasks.blocked || ''}</Text>},
  {key: 'moved', header: 'Last moved', width: 112, isFixed: true, end: true, cell: item => row(item) && <Moved row={row(item)!} now={now} />},
];

/** The same goal as a phone's row. */
function PhoneGoal({row, lead, now, isLeadNamed = true}: {row: GoalRow; lead?: Lead; now: number; isLeadNamed?: boolean}) {
  const line = note(row);
  return (
    <ListItem
      align="first-line"
      startContent={<Shape state={row.mark} label={SAYS[row.mark]} />}
      href={goalAddress(row.id)}
      label={<Text display="block" weight="medium" maxLines={3} textWrap="wrap" wordBreak="break-word">{row.text}</Text>}
      description={
        <VStack gap={0.5}>
          {isLeadNamed && lead && <Text type="code" color={lead.goneSince ? 'secondary' : 'primary'} wordBreak="break-word">{short(lead.agent)}</Text>}
          {isLeadNamed && !lead && <Tagged label="Nobody yet" />}
          {lead?.goneSince ? <Tagged label={`Gone for ${brief(lead.goneSince, now)}`} /> : line && <Yellow>{line}</Yellow>}
          <Dim>
            {!!row.waits?.n && (
              <span style={{color: 'var(--color-text-orange)', fontWeight: 600}}>{row.waits.ask ? waitsSays(row) : `${row.waits.n} wait${row.waits.n === 1 ? 's' : ''} for you`}</span>
            )}
            {[row.waits?.n ? '' : null, row.tasks.all ? `${row.tasks.done} of ${row.tasks.all} done` : 'No task yet', row.tasks.blocked ? `${row.tasks.blocked} blocked` : null].filter(s => s !== null).join(' · ')}
          </Dim>
          {!!row.stillDays && <Tagged label={`Has not moved for ${row.stillDays} days`} />}
        </VStack>
      }
      endContent={row.stillDays ? undefined : <Text type="supporting" color="secondary" hasTabularNumbers>{brief(row.moved, now)}</Text>}
    />
  );
}

function Grow<T>({items, row, isWhole}: {items: T[]; row: (item: T) => ReactNode; isWhole?: boolean}) {
  const drawn = useGrowing(items.length, undefined, isWhole);
  return <List hasDividers density="spacious">{items.slice(0, drawn).map(row)}</List>;
}

const Title = ({children}: {children: string}) => <Heading level={3} accessibilityLevel={2} wordBreak="break-word">{children}</Heading>;

function ByProject({goals, filter, paneOf, now}: ListProps) {
  const {isMobile} = useAppShellMobile();
  const leadOf = new Map(goals.byLead.flatMap(g => g.goals.map(id => [id, g.lead] as const)));
  const shown = goals.rows.filter(r => matches(filter, r.text, r.project, r.lead && short(r.lead.agent)));
  if (!shown.length) return <EmptyState headingLevel={2} isCompact title="Nothing matches the filter" description="Clear the filter to see everything." />;
  return (
    <>
      {goals.projects.map(({name}) => {
        const rows = shown.filter(r => r.project === name).map(r => ({...r, key: r.id}));
        if (!rows.length) return null;
        const isWhole = rows.some(r => r.id === opened);
        return (
          <VStack key={name} gap={2}>
            <Title>{name}</Title>
            {isMobile ? (
              <Card padding={0}>
                <Grow items={rows} isWhole={isWhole} row={r => <PhoneGoal key={r.id} row={r} lead={r.lead ?? leadOf.get(r.id)} now={now} />} />
              </Card>
            ) : (
              <Sheet
                isRoomy
                filter=""
                isWhole={isWhole}
                rows={rows}
                columns={[
                  {key: 'goal', header: 'Goal', width: 340, cell: r => <GoalLink row={r} />},
                  {key: 'lead', header: 'Lead', width: 244, isFixed: true, cell: r => <LeadCell lead={r.lead} noteLine={note(r)} paneOf={paneOf} now={now} />},
                  ...numbers<GoalRow & {key: string}>(r => r, now),
                ]}
              />
            )}
          </VStack>
        );
      })}
    </>
  );
}

type ListProps = {goals: GoalsBoard; filter: string; paneOf: Paneof; now: number};
type LeadRow = {key: string; lead?: Lead; isFirst: boolean; row?: GoalRow; noGoalSince?: string};

/** The same goals by who answers for them, in the hub's order. */
function ByLead({goals, filter, paneOf, now, board}: ListProps & {board: Board}) {
  const {isMobile} = useAppShellMobile();
  const byId = new Map(goals.rows.map(r => [r.id, r]));
  const groups = goals.byLead
    .map((group, at) => {
      const name = group.lead && short(group.lead.agent);
      const rows = group.goals.flatMap(id => byId.get(id) ?? []);
      return {...group, at, rows: matches(filter, name) ? rows : rows.filter(r => matches(filter, r.text, r.project))};
    })
    .filter(g => g.rows.length || (g.noGoalSince !== undefined && matches(filter, g.lead && short(g.lead.agent))));
  if (!groups.length) return <EmptyState headingLevel={2} isCompact title="Nothing matches the filter" description="Clear the filter to see everything." />;
  const mark = (lead: Lead) => {
    const state = agentsOf(board)[lead.agent]?.state;
    return <Shape state={markOf(state)} label={state ?? 'not up'} />;
  };
  const noGoal = (since: string) => <Tagged label={`No goal, started ${ago(since, now)}`} />;
  if (isMobile) {
    // Nobody answers for these: one card, above the leads.
    const isNobody = (g: (typeof groups)[number]) => g.rows.length > 0 && (!g.lead || !!g.lead.goneSince);
    const nobody = groups.filter(isNobody).flatMap(g => g.rows.map(row => ({row, lead: g.lead})));
    return (
      <VStack gap={3}>
        {nobody.length > 0 && (
          <Card padding={0}>
            <div style={{padding: 'var(--spacing-3)'}}>
              <Heading level={4} accessibilityLevel={2}><span style={{color: 'var(--color-text-yellow)'}}>{`Nobody answers for ${plural(nobody.length, 'goal')}`}</span></Heading>
            </div>
            <Divider />
            <List hasDividers density="spacious">
              {nobody.map(({row, lead}) => <PhoneGoal key={row.id} row={row} lead={lead} now={now} />)}
            </List>
          </Card>
        )}
        {groups.filter(g => !isNobody(g)).map(g => {
          const pane = g.lead && !g.lead.goneSince ? paneOf(g.lead.agent) : null;
          return (
            <Card key={g.at} padding={0}>
              <List hasDividers density="spacious">
                <ListItem
                  align="first-line"
                  startContent={g.lead && !g.lead.goneSince ? mark(g.lead) : undefined}
                  href={pane ?? undefined}
                  label={g.lead ? <Text type="code" weight="semibold" wordBreak="break-word">{short(g.lead.agent)}</Text> : <Tagged label="Nobody yet" />}
                  description={g.lead?.goneSince ? <Tagged label={`Gone for ${brief(g.lead.goneSince, now)}`} /> : g.noGoalSince ? noGoal(g.noGoalSince) : undefined}
                  endContent={pane ? <HStack gap={1} vAlign="center"><Text type="supporting" color="secondary">Open pane</Text><Icon icon={ChevronRight} color="secondary" size="sm" /></HStack> : undefined}
                />
                {g.rows.map(r => <PhoneGoal key={r.id} row={r} lead={g.lead} now={now} isLeadNamed={false} />)}
              </List>
            </Card>
          );
        })}
      </VStack>
    );
  }
  const rows = groups.flatMap((g): LeadRow[] =>
    g.rows.length
      ? g.rows.map((row, i) => ({key: row.id, lead: g.lead, isFirst: i === 0, row}))
      : [{key: `lead:${g.at}`, lead: g.lead, isFirst: true, noGoalSince: g.noGoalSince}],
  );
  return (
    <Sheet
      isRoomy
      filter=""
      isWhole={rows.some(r => r.row?.id === opened)}
      rows={rows}
      columns={[
        {key: 'lead', header: 'Lead', width: 254, isFixed: true, cell: ({lead, isFirst}) =>
          isFirst && (!lead ? <Tagged label="Nobody yet" /> : (
            <HStack gap={2} vAlign="start">
              {!lead.goneSince && <span style={{paddingTop: 'var(--spacing-0-5)'}}>{mark(lead)}</span>}
              <VStack gap={0.5}>
                <AgentName agent={lead.agent} to={lead.goneSince ? null : paneOf(lead.agent)} isGone={!!lead.goneSince} isStrong />
                {lead.goneSince && <Tagged label={`Gone for ${brief(lead.goneSince, now)}`} />}
              </VStack>
            </HStack>
          ))},
        {key: 'goal', header: 'Goal', width: 340, cell: ({row, noGoalSince}) =>
          row ? (
            <VStack gap={0.5}>
              <GoalLink row={row} />
              {!row.lead?.goneSince && note(row) && <div style={{paddingInlineStart: 'var(--spacing-6)'}}><Yellow>{note(row)!}</Yellow></div>}
            </VStack>
          ) : noGoalSince && noGoal(noGoalSince)},
        ...numbers<LeadRow>(r => r.row, now),
      ]}
    />
  );
}

function summary({counts: c}: GoalsBoard): string {
  return `${[
    plural(c.goals, 'goal'),
    c.waits ? `${plural(c.waits, 'thing')} wait${c.waits === 1 ? 's' : ''} for you` : '',
    c.still ? `${c.still} ${c.still === 1 ? 'does' : 'do'} not move` : '',
    c.nobody ? `nobody answers for ${c.nobody}` : '',
  ].filter(Boolean).join(', ')}.`;
}

function Lists({board, goals, token, filter, onFilter, isByLead, now}: {board: Board; goals: GoalsBoard; token: string; filter: string; onFilter: (f: string) => void; isByLead: boolean; now: number}) {
  const {isMobile} = useAppShellMobile();
  const paneOf = usePanes(token, goals.rows.length > 0);
  // Back from a goal: to the row it was opened from.
  useEffect(() => {
    if (!opened) return;
    // By the address: a table's cell and a phone's row both hold that link.
    document.querySelector<HTMLElement>(`[role=main] a[href="${CSS.escape(goalAddress(opened))}"]`)?.focus();
    opened = null;
  }, []);
  if (!goals.rows.length && !goals.byLead.length) {
    return (
      <VStack gap={6}>
        <HStack gap={3} hAlign="between" vAlign="center">
          <Heading level={1}>Goals</Heading>
          <TitleStart />
        </HStack>
        <EmptyState headingLevel={2} title="No goals yet" description="Say in your own words what should be true in the end. The coordinator writes it down as a goal, splits it into tasks and starts the work. You can change the words at any time." actions={<Button label="Start new" variant="primary" icon={<Icon icon={Plus} />} onClick={openStartNew} />} />
      </VStack>
    );
  }
  const List_ = isByLead ? ByLead : ByProject;
  return (
    <Page title="Goals" summary={summary(goals)} filter={filter} onFilter={onFilter}>
      <HStack>
        <SegmentedControl label="Show the goals" size={isMobile ? 'lg' : 'md'} style={isMobile ? {minHeight: 44} : undefined} value={isByLead ? 'leads' : 'projects'} onChange={v => void (location.hash = v === 'leads' ? 'goals/leads' : 'goals')}>
          <SegmentedControlItem style={isMobile ? {minHeight: 44} : undefined} value="projects" label="By project" />
          <SegmentedControlItem style={isMobile ? {minHeight: 44} : undefined} value="leads" label="By lead" />
        </SegmentedControl>
      </HStack>
      <List_ board={board} goals={goals} filter={filter} paneOf={paneOf} now={now} />
    </Page>
  );
}

// ---- One goal ----

const Section = ({title, end, children}: {title: string; end?: ReactNode; children: ReactNode}) => (
  <VStack gap={2}>
    <HStack gap={3} vAlign="center" hAlign="between" wrap="wrap">
      <Title>{title}</Title>
      {end}
    </HStack>
    {children}
  </VStack>
);
const Words = ({children}: {children: ReactNode}) => <Text display="block" textWrap="wrap" wordBreak="break-word">{children}</Text>;
const PullLink = ({pr}: {pr: Pull}) => <ExtLink href={pr.url} type="supporting">{`PR #${pr.number}`}</ExtLink>;

function WaitsForYou({goal, board, now}: {goal: GoalPage; board: Board; now: number}) {
  const {isMobile} = useAppShellMobile();
  const size = isMobile ? ('md' as const) : ('sm' as const);
  const asking = <Shape state="asking" label="waits for you" />;
  const rows: ReactNode[] = [];
  const by = (agent: string, at: string) => `${short(agent)} · ${ago(at, now)}`;
  if (goal.closing) rows.push(<ListItem key="close" align="first-line" startContent={asking} label={<Words>Is this goal reached?</Words>} description={<Dim>{by(goal.closing.by, goal.closing.at)}</Dim>} />);
  if (goal.change) rows.push(<ListItem key="change" align="first-line" startContent={asking} label={<Words>Change this goal?</Words>} description={<Dim>{by(goal.change.by, goal.change.at)}</Dim>} />);
  for (const {id, holds} of goal.asks) {
    const item = board.inbox?.find(i => i.id === id);
    if (!item || item.answer) continue;
    rows.push(
      <ListItem
        key={id}
        align="first-line"
        startContent={asking}
        label={<Words>{item.ask.question}</Words>}
        href={isMobile ? `#inbox/${encodeURIComponent(id)}` : undefined}
        description={
          <VStack gap={0.5}>
            <Dim>
              {item.blocks && <span style={{color: 'var(--color-text-orange)', fontWeight: 600}}>Blocks work · </span>}
              {by(item.ask.by, item.ask.since)}
            </Dim>
            {holds && (
              <Dim>
                {`Holds up: ${holds.title}`}
                {/* A phone's whole row is a link already: a link does not stand in a link. */}
                {holds.url && holds.ref && <>{', '}{isMobile ? holds.ref.slice(holds.ref.indexOf('#')) : <ExtLink href={holds.url} type="supporting">{holds.ref.slice(holds.ref.indexOf('#'))}</ExtLink>}</>}
                {holds.pr && <>{', '}{isMobile ? `PR #${holds.pr.number}` : <PullLink pr={holds.pr} />}{holds.pr.says ? `: ${holds.pr.says}` : ''}</>}
              </Dim>
            )}
          </VStack>
        }
        endContent={isMobile ? <Icon icon={ChevronRight} color="secondary" size="sm" /> : <Button size="sm" variant="primary" label="Answer" href={`#inbox/${encodeURIComponent(id)}`} />}
      />,
    );
  }
  for (const {id, what, pr, since, agentGone} of goal.forYou) {
    const open = pr && <Button size={size} variant="secondary" label={`Open PR #${pr.number}`} href={pr.url} target="_blank" />;
    rows.push(
      <ListItem
        key={id}
        align="first-line"
        startContent={asking}
        label={<Words>{pr ? `Look at PR #${pr.number}: ${what}` : what}</Words>}
        description={
          <VStack gap={1.5} hAlign="start">
            <Dim>{`Since ${day(since)}.${agentGone ? ' Its agent is gone.' : ''}`}</Dim>
            {isMobile && open}
          </VStack>
        }
        endContent={isMobile ? undefined : open}
      />,
    );
  }
  if (!rows.length) return null;
  return (
    <Section title={`Waits for you ${goal.waits}`}>
      {rows.map((row, at) => (
        <Card key={at} padding={0}>
          <List density="spacious">{row}</List>
        </Card>
      ))}
    </Section>
  );
}

function LeadCard({goal, paneOf, now}: {goal: GoalPage; paneOf: Paneof; now: number}) {
  const {isMobile} = useAppShellMobile();
  const {lead, behind, said, words} = goal;
  const pane = lead && !lead.goneSince ? paneOf(lead.agent) : null;
  if (goal.phase !== 'open' && goal.phase !== 'closing' && !lead) return null;
  const open = pane && <Button size={isMobile ? 'md' : 'sm'} variant="secondary" label="Open pane" href={pane} />;
  return (
    <Card padding={4}>
      <VStack gap={3}>
        <HStack gap={3} vAlign="center" hAlign="between" wrap="wrap">
          <Words>
            {lead ? (
              <><Text type="code" weight="semibold" color={lead.goneSince ? 'secondary' : undefined}>{short(lead.agent)}</Text>{lead.goneSince ? '' : ' answers for this goal'}</>
            ) : 'Nobody answers for this goal yet'}
          </Words>
          {!isMobile && open}
        </HStack>
        {lead?.goneSince && <Tagged label={`Gone for ${brief(lead.goneSince, now)}: nobody answers for this goal`} />}
        {behind && !lead?.goneSince && (
          <div style={{borderInlineStart: '3px solid var(--color-text-yellow)', paddingInlineStart: 'var(--spacing-3)'}}>
            {behind.works !== words.version && (
              <Text display="block" weight="semibold">
                {behind.works ? `Works to version ${behind.works}. Version ${words.version} is current.` : `Has not confirmed version ${words.version} yet.`}
              </Text>
            )}
            {behind.newIn?.map(({was, now: is}) => <Words key={was + is}>{`New in version ${words.version}: “${was}” is now “${is}”.`}</Words>)}
            <Words>
              {[
                behind.toldAt && `Told ${ago(behind.toldAt, now)}${behind.works ? ', not confirmed yet' : ''}.`,
                behind.notLooked ? `${plural(behind.notLooked, 'open task')} not looked at ${behind.works ? 'since the change' : 'yet'}.` : '',
              ].filter(Boolean).join(' ')}
            </Words>
          </div>
        )}
        {said && (
          <VStack gap={0.5} style={{maxWidth: '75ch'}}>
            <Words>{`“${said.text}”`}</Words>
            <Dim>{ago(said.at, now)}</Dim>
          </VStack>
        )}
        {isMobile && open && <HStack>{open}</HStack>}
      </VStack>
    </Card>
  );
}

function Facts({goal, now}: {goal: GoalPage; now: number}) {
  const {isMobile} = useAppShellMobile();
  const c = goal.counts;
  const facts = [
    {is: String(goal.waits), says: goal.waits === 1 ? 'waits for you' : 'wait for you', hue: goal.waits ? 'orange' : undefined},
    {is: `${c.done} of ${c.all}`, says: 'tasks done'},
    {is: String(c.working), says: 'in work'},
    {is: String(c.blocked), says: 'blocked'},
    {is: String(c.todo), says: 'not started'},
    {is: c.stillDays ? `${c.stillDays} days ago` : ago(c.moved, now), says: 'last moved', hue: c.stillDays ? 'yellow' : undefined},
  ];
  return (
    <Card padding={4}>
      <HStack gap={4} hAlign="between" wrap="wrap">
        {facts.map(f => (
          <VStack key={f.says} gap={0.5} style={isMobile ? {minWidth: 'calc(var(--spacing-12) * 2)'} : undefined}>
            <Text size="lg" weight="semibold" hasTabularNumbers>
              <span style={f.hue ? {color: `var(--color-text-${f.hue})`} : undefined}>{f.is}</span>
            </Text>
            <Dim>{f.says}</Dim>
          </VStack>
        ))}
      </HStack>
    </Card>
  );
}

/** A link a finger can hit. */
const TALL = {display: 'inline-flex', alignItems: 'center', minHeight: 44, minWidth: 44} as const;

const KINDS = [['blocked', 'Blocked', 'stuck'], ['working', 'In work', 'working'], ['todo', 'Not started', 'idle'], ['done', 'Done', 'done']] as const;
const SINCE = {blocked: 'blocked', working: 'in work', todo: 'added', done: 'done'};
/** How many of a group show before "n more". */
const CAP = 5;

function Tasks({tasks, lead, board, paneOf, now}: {tasks: GoalTask[]; lead?: Lead; board: Board; paneOf: Paneof; now: number}) {
  const {isMobile} = useAppShellMobile();
  const [hasAgents, setAgents] = useState(false);
  const [open, setOpen] = useState<Partial<Record<GoalTask['kind'], boolean>>>({});
  const agents = new Set(tasks.flatMap(t => t.agents?.map(a => a.agent) ?? [])).size;
  const when = (t: GoalTask) => `${SINCE[t.kind]} ${brief(t.since, now)}${t.kind === 'todo' || t.kind === 'done' ? ' ago' : ''}`;
  const task = (t: GoalTask, mark: 'stuck' | 'working' | 'idle' | 'done', says: string) => (
    <ListItem
      key={t.id}
      align="first-line"
      startContent={<Shape state={mark} label={says} />}
      label={<Words>{t.title}{t.notLooked && <>{' '}<Token size="sm" color="yellow" label="Not looked at" /></>}</Words>}
      description={
        <VStack gap={0.5}>
          {isMobile ? (
            <Dim>{[when(t), t.pr?.says].filter(Boolean).join(' · ')}</Dim>
          ) : (
            (t.url || t.pr) && (
              <Dim>
                {t.url && t.ref && <ExtLink href={t.url} type="supporting">{t.ref}</ExtLink>}
                {t.url && t.pr && ' · '}
                {t.pr && <><PullLink pr={t.pr} />{t.pr.says ? `: ${t.pr.says}` : ''}</>}
              </Dim>
            )
          )}
          {t.why && <Dim>{t.why}</Dim>}
          {isMobile && (t.url || t.pr) && (
            <HStack gap={5} vAlign="center">
              {t.url && t.ref && <ExtLink href={t.url} style={TALL}>{t.ref.slice(t.ref.indexOf('#'))}</ExtLink>}
              {t.pr && <ExtLink href={t.pr.url} style={TALL}>{`PR #${t.pr.number}`}</ExtLink>}
            </HStack>
          )}
          {hasAgents && t.agents?.map(a => {
            const {state, since} = agentsOf(board)[a.agent] ?? {};
            const pane = paneOf(a.agent);
            return (
              <HStack key={a.agent} gap={2} vAlign="center" wrap="wrap">
                <Shape state={markOf(state)} label={state ?? 'not up'} />
                <Text type="code" color="secondary" wordBreak="break-word">{short(a.agent)}</Text>
                <Text type="supporting" color="secondary">{[a.does, state && since ? `${state} for ${brief(since, now)}` : 'not up'].join(', ')}</Text>
                {pane && <Link href={pane} type="supporting" style={isMobile ? {display: 'inline-flex', alignItems: 'center', minHeight: 44} : undefined}>Open pane</Link>}
              </HStack>
            );
          })}
        </VStack>
      }
      endContent={isMobile ? undefined : <Text type="supporting" color="secondary" textWrap="nowrap">{when(t)}</Text>}
    />
  );
  return (
    <Section
      title="Tasks"
      end={agents > 0 && (
        <Button size={isMobile ? 'md' : 'sm'} variant="secondary" aria-pressed={hasAgents} label={hasAgents ? 'Hide agents' : `Show ${plural(agents, 'agent')}`} icon={<Icon icon={hasAgents ? ChevronUp : ChevronDown} />} onClick={() => setAgents(!hasAgents)} />
      )}>
      <Card padding={0}>
        {!tasks.length && <EmptyState headingLevel={3} isCompact title="No task yet" description={lead ? `${short(lead.agent)} makes the tasks.` : 'The coordinator is choosing a lead. The lead makes the tasks.'} />}
        {KINDS.map(([kind, title, mark]) => {
          const of = tasks.filter(t => t.kind === kind);
          if (!of.length) return null;
          const shown = open[kind] ? of : kind === 'done' ? [] : of.slice(0, CAP);
          return (
            <VStack key={kind} gap={0}>
              {kind !== tasks[0].kind && <Divider />}
              {shown.length > 0 && kind !== 'done' && (
                <div style={{padding: 'var(--spacing-3) var(--spacing-4) 0'}}>
                  <Heading level={5} accessibilityLevel={3} color="secondary">{`${title} ${of.length}`}</Heading>
                </div>
              )}
              {shown.length > 0 && <Grow items={shown} row={t => task(t, mark, title)} />}
              {of.length > shown.length && (
                <List density="spacious">
                  <ListItem label={<Text color="secondary">{kind === 'done' ? `Done ${of.length}` : `${of.length - shown.length} more`}</Text>} endContent={<Icon icon={ChevronDown} color="secondary" size="sm" />} onClick={() => setOpen({...open, [kind]: true})} />
                </List>
              )}
            </VStack>
          );
        })}
      </Card>
    </Section>
  );
}

function Made({d, now}: {d: Decision; now: number}) {
  return (
    <ListItem
      label={<Dim>{d.struck ? 'Struck out: does not count' : (d.question ?? 'No question was asked')}</Dim>}
      description={
        <VStack gap={0.5}>
          <Words>{d.struck ? <s>{`“${d.words}”`}</s> : d.noted ? `“${d.words}”` : d.words}</Words>
          {d.changes && <Dim>{`Changes what you decided on ${day(d.changes.at)}: ${[d.changes.question, d.changes.words].filter(Boolean).join(' ')}`}</Dim>}
          <Dim>
            {[
              d.noted ? `said in ${d.noted.said === 'chat' ? 'chat' : 'Start new'}, written down by ${short(d.noted.by)}` : 'You',
              dayTime(d.at),
              d.version && `made for version ${d.version}`,
            ].filter(Boolean).join(' · ')}
          </Dim>
          {d.struck && <Dim>{`struck out by you · ${ago(d.struck.at, now)}`}</Dim>}
        </VStack>
      }
    />
  );
}

/** "Goals / project", and on a phone a press back. */
function Crumb({project}: {project?: string}) {
  const {isMobile} = useAppShellMobile();
  return (
    <HStack gap={2} vAlign="center" wrap="wrap">
      {isMobile ? (
        <IconButton label="Back to Goals" variant="secondary" icon={<Icon icon={ChevronLeft} />} href="#goals" />
      ) : (
        <Link href="#goals" color="primary">Goals</Link>
      )}
      <StackItem size="fill" style={{minWidth: 0}}>
        {project && <Text color="secondary" wordBreak="break-word">{isMobile ? project : `/ ${project}`}</Text>}
      </StackItem>
      <TitleStart />
    </HStack>
  );
}

function OneGoal({id, board, token, now}: {id: string; board: Board; token: string; now: number}) {
  const {isMobile} = useAppShellMobile();
  const path = GOAL_PATHS.goal(id);
  const goal = useAsked<GoalPage>(path, token, 3000);
  const paneOf = usePanes(token, goal !== null);
  const top = useRef<HTMLDivElement>(null);
  const isDrawn = goal !== null;
  useEffect(() => {
    opened = id;
    // Gone to another tab: coming to Goals later is no way back, and takes no focus.
    return () => void (location.hash.startsWith('#goals') || (opened = null));
  }, [id]);
  // The page opens at its top, and a screen reader at its name.
  useEffect(() => {
    if (isDrawn) top.current?.focus();
  }, [isDrawn]);
  if (!goal) {
    return (
      <VStack gap={4}>
        <Crumb />
        {isSettled(path, token) ? (
          <EmptyState headingLevel={1} title="No goal to show" description="The hub did not give this goal. Asking again." />
        ) : (
          [0, 1, 2].map(i => <Skeleton key={i} height={20} width="100%" index={i} />)
        )}
      </VStack>
    );
  }
  const {words} = goal;
  const {head, rest} = headed(words.text);
  const isEnded = goal.phase === 'reached' || goal.phase === 'dropped';
  return (
    <VStack gap={6}>
      <VStack gap={3}>
        <Crumb project={goal.project} />
        <VStack gap={2}>
          <div ref={top} tabIndex={-1} style={{outline: 'none'}}>
            <Heading level={isMobile ? 2 : 1} accessibilityLevel={1} wordBreak="break-word">{head}</Heading>
          </div>
          {rest && <Text display="block" wordBreak="break-word" style={{maxWidth: '75ch'}}>{rest}</Text>}
          {words.known && (
            <Text color="secondary" display="block" wordBreak="break-word" style={{maxWidth: '75ch'}}>
              <b>Reached when: </b>{words.known}
            </Text>
          )}
          <HStack gap={3} vAlign="center" wrap="wrap">
            {isEnded && <Token size="sm" color={goal.phase === 'reached' ? 'green' : 'default'} label={goal.phase === 'reached' ? 'Reached' : 'Dropped'} />}
            <Text display="block">
              <b>{`Version ${words.version}`}</b>
              {`, ${words.version > 1 ? 'changed' : 'written'} by ${short(words.by)} ${ago(words.at, now)}${words.accepted ? ', you said yes' : words.canAccept ? ', not accepted by you yet' : ''}`}
            </Text>
          </HStack>
        </VStack>
      </VStack>
      <WaitsForYou goal={goal} board={board} now={now} />
      <LeadCard goal={goal} paneOf={paneOf} now={now} />
      <Facts goal={goal} now={now} />
      {goal.others.length > 0 && (
        <Section title="Waits for others">
          <Card padding={0}>
            <List hasDividers density="spacious">
              {goal.others.map(o => (
                <ListItem key={o.id} align="first-line" startContent={<Shape state="idle" label="waits" />} label={<Words>{o.what}</Words>}
                  description={<Dim>{`waits for ${o.on} since ${day(o.since)}${o.followed === false ? ', nobody follows it' : ''}`}</Dim>} />
              ))}
            </List>
          </Card>
        </Section>
      )}
      <Tasks tasks={goal.tasks} lead={goal.lead} board={board} paneOf={paneOf} now={now} />
      <Section title="Decisions">
        {goal.decisions.length ? (
          <Card padding={0}>
            <List hasDividers density="spacious">{goal.decisions.map(d => <Made key={d.id} d={d} now={now} />)}</List>
          </Card>
        ) : <Text color="secondary">None yet.</Text>}
      </Section>
    </VStack>
  );
}

export function GoalsTab({board, filter, onFilter, token, card, skew}: TabProps) {
  const {goals} = board;
  const now = Date.now() + skew;
  const to = route(card);
  if (!goals) {
    return (
      <VStack gap={6}>
        <HStack gap={3} hAlign="between" vAlign="center">
          <Heading level={1}>Goals</Heading>
          <TitleStart />
        </HStack>
        <EmptyState headingLevel={2} title="This hub sends no goals" description="Update the hub to see them." />
      </VStack>
    );
  }
  if (to.page === 'goal') return <OneGoal key={to.id} id={to.id} board={board} token={token} now={now} />;
  return <Lists board={board} goals={goals} token={token} filter={filter} onFilter={onFilter} isByLead={to.page === 'leads'} now={now} />;
}
