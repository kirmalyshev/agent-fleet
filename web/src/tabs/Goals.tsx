// The Goals tab (#2130): the goals by project and by lead, and one goal. The hub counts and
// decides (`goals.ts`); this draws it.
import {useCallback, useEffect, useRef, useState, type ReactNode} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {Collapsible} from '@astryxdesign/core/Collapsible';
import {Divider} from '@astryxdesign/core/Divider';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {Icon} from '@astryxdesign/core/Icon';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {List, ListItem} from '@astryxdesign/core/List';
import {SegmentedControl, SegmentedControlItem} from '@astryxdesign/core/SegmentedControl';
import {Skeleton} from '@astryxdesign/core/Skeleton';
import {Heading, Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import {ChevronRight, Plus} from 'lucide-react';
import type {Board} from '../board.ts';
import {FirstSteps} from '../FirstSteps.tsx';
import {AgentLink} from '../agentLink.tsx';
import {GOAL_PATHS, hasGoals, type GoalPage, type GoalProject, type GoalRow, type GoalsBoard, type Lead} from '../goals.ts';
import {ago, brief, day, goalAddress, headed, matches, plural, route, rulesAddress, short} from '../goalsView.ts';
import {usePanes} from '../OpenPane.tsx';
import {Page} from '../Page.tsx';
import {openStartNew, TitleStart} from '../StartNew.tsx';
import {markOf} from '../StateMark.tsx';
import {askStatus, isSettled, useAsked} from '../useAsked.ts';
import {useGrowing} from '../useGrowing.ts';
import {Accept, ChangeAsked, ChangeGoal, CloseAsked, Give, Reopen, Reword} from './GoalActs.tsx';
import {ProjectFoot} from './ProjectFoot.tsx';
import {WorkWithNoGoal} from './NoGoal.tsx';
import {OneHistory} from './History.tsx';
import {GoalsMap} from './GoalsMap.tsx';
import {GoalsOrder} from './GoalsOrder.tsx';
import {goToGoal, goToNeed, NeedsYou, useNeeds} from './NeedsYou.tsx';
import {Bar, Holds} from './Way.tsx';
import {OrderOfProjects} from './ProjectOrder.tsx';
import {ProposalsPage} from './Proposals.tsx';
import {BetweenLeads, DecidedByLeads} from './GoalLeads.tsx';
import {GoalStages, isStageWait, stagesAsk} from './GoalStages.tsx';
import {GoalTalk} from './GoalTalk.tsx';
import {GoalTop, topOf} from './GoalTop.tsx';
import {GoalWay} from './GoalWay.tsx';
import {NewNotes, NotesPage} from './Notes.tsx';
import {NotAGoalLine, useNotAGoal} from './NotAGoal.tsx';
import {notGoal, sayNotAGoal} from '../goalNo.ts';
import {ExtLink} from '../ExtLink.tsx';
import {webUrl} from '../inbox.ts';
import type {Item} from '../inbox.ts';
import {Banner} from '@astryxdesign/core/Banner';
import {Asks, decisionsAddress, DecisionsPage, GoalDecisions} from './Decisions.tsx';
import {agentsOf, Crumb, Dim, EndedLine, isProposed, markedAs, SAYS, Section, Shape, Tagged, TALL, Title, Words, Yellow, type Paneof, useAtHeading} from './goalParts.tsx';
import {Sheet, type Column} from './Sheet.tsx';
import type {TabProps} from './tab.ts';

/** The goal opened last: coming Back, the focus returns to it. */
let opened: string | null = null;


/** The tag of a lead that is gone; how long, where the hub knows. */
const gone = (lead: Lead, now: number) => (lead.goneSince ? `Gone for ${brief(lead.goneSince, now)}` : 'Gone');
const asksToAccept = (row: GoalRow) => isProposed(row) && !row.notAGoal;
const Proposed = () => <Token size="sm" label="New goal" />;
const Nobody = ({isQuiet}: {isQuiet: boolean}) => (isQuiet ? <Dim>Nobody yet</Dim> : <Tagged label="Nobody yet" />);

/** What a row says of the lead's words. */
const note = ({behind}: GoalRow): string | null => (behind ? 'has not confirmed your last change yet' : null);

/** `onGive` opens the goal page's window, where nobody answers for the goal (#2881). */
function LeadCell({lead, noteLine, now, isQuiet, askedAt, onGive}: {lead?: Lead; noteLine: string | null; now: number; isQuiet: boolean; askedAt?: string; onGive?: () => void}) {
  const asked = askedAt && <Dim>{askedSays(askedAt, now)}</Dim>;
  const give = onGive && (!lead || lead.gone) && <Button size="sm" variant="secondary" label={lead ? 'Give to another' : 'Give to a lead'} onClick={onGive} />;
  if (!lead) return <VStack gap={1} hAlign="start"><Nobody isQuiet={isQuiet} />{asked}{give}</VStack>;
  return (
    <VStack gap={1} hAlign="start">
      <AgentLink agent={lead.agent} color={lead.gone ? 'secondary' : undefined} />
      {lead.gone ? <Tagged label={gone(lead, now)} /> : noteLine && <Yellow>{noteLine}</Yellow>}
      {asked}
      {give}
    </VStack>
  );
}

/** Whether a box is narrower than `width`: a table in it is then cut off at the side. */
function useNarrowerThan(width: number) {
  const [isNarrower, setNarrower] = useState(false);
  const ref = useCallback((box: HTMLElement | null) => {
    if (!box) return;
    const watch = new ResizeObserver(([entry]) => setNarrower(entry!.contentRect.width < width));
    watch.observe(box);
    return () => watch.disconnect();
  }, [width]);
  return [ref, isNarrower] as const;
}
/** The columns of each goals table together: narrower, "Last moved" is out of sight. */
const BY_PROJECT_WIDTH = 920;
const BY_LEAD_WIDTH = 930;

/** What the row says after "Give to a lead" with the coordinator to choose (#2881). */
const askedSays = (at: string, now: number) => `You asked the coordinator for a lead ${now - Date.parse(at) < 60_000 ? 'just now' : ago(at, now)}`;

const Moved = ({row, now}: {row: GoalRow; now: number}) =>
  row.stillDays ? <Token size="sm" color="yellow" label={`${row.stillDays} days ago`} /> : <Text color="secondary" hasTabularNumbers textWrap="nowrap">{ago(row.moved, now)}</Text>;

/** A goal that waits for its first yes: said on its row, answered on its page. It has no line of
 *  its own yet, so what else of it waits is counted here. */
const StartIt = ({id, n = 0}: {id: string; n?: number}) => (
  <Link href={goalAddress(id)} type="supporting" hasUnderline>
    <Text type="supporting" weight="semibold">{`${n ? `${n} wait${n === 1 ? 's' : ''} for you · ` : ''}Start it?`}</Text>
  </Link>
);

/** A goal's words, the link to it, cut after two lines in a table. */
function GoalLink({row, skew}: {row: GoalRow; skew: number}) {
  const not = useNotAGoal(row.id, row);
  return (
    <HStack gap={2} vAlign="start">
      <span style={{paddingTop: 'var(--spacing-0-5)'}}><Shape state={markedAs(row)} label={SAYS[markedAs(row)]} /></span>
      <StackItem size="fill" style={{minWidth: 0}}>
        <VStack gap={1} hAlign="start">
          <Link href={goalAddress(row.id)} color={not.away ? 'secondary' : 'primary'}>
            <Text display="block" weight="medium" color={not.away ? 'secondary' : undefined} maxLines={2} wordBreak="break-word">{row.text}</Text>
          </Link>
          {isProposed(row) && !asksToAccept(row) && !not.away && <Proposed />}
          <Holds id={row.id} holds={row.holds} now={Date.now() - skew} />
          {asksToAccept(row) && !not.away && <StartIt id={row.id} n={row.waits?.n} />}
          <NotAGoalLine id={row.id} {...not} skew={skew} />
        </VStack>
      </StackItem>
    </HStack>
  );
}

const numbers = <T,>(row: (item: T) => GoalRow | undefined, now: number): Column<T & {key: string}>[] => [
  {key: 'way', header: 'Progress', width: 230, isFixed: true, cell: item => row(item) && <Bar way={row(item)!.way} />},
  {key: 'moved', header: 'Last moved', width: 112, isFixed: true, end: true, cell: item => row(item) && <Moved row={row(item)!} now={now} />},
];

/** The same goal as a phone's row. */
function PhoneGoal({row, lead, now, skew, isLeadNamed = true}: {row: GoalRow; lead?: Lead; now: number; skew: number; isLeadNamed?: boolean}) {
  const line = note(row);
  const not = useNotAGoal(row.id, row);
  // Held: the row folds, with its Undo, and is a link no more.
  if (not.away) {
    return (
      <ListItem
        align="first-line"
        startContent={<Shape state="proposed" label="new goal" />}
        label={<Text display="block" color="secondary" maxLines={2} textWrap="wrap" wordBreak="break-word">{row.text}</Text>}
        description={<NotAGoalLine id={row.id} {...not} skew={skew} />}
      />
    );
  }
  return (
    <ListItem
      align="first-line"
      startContent={<Shape state={markedAs(row)} label={SAYS[markedAs(row)]} />}
      href={goalAddress(row.id)}
      label={<Text display="block" weight="medium" maxLines={3} textWrap="wrap" wordBreak="break-word">{row.text}</Text>}
      description={
        <VStack gap={0.5}>
          {isProposed(row) && !asksToAccept(row) && <HStack><Proposed /></HStack>}
          {isLeadNamed && lead && <Text type="code" color={lead.gone ? 'secondary' : 'primary'} wordBreak="break-word">{short(lead.agent)}</Text>}
          {isLeadNamed && !lead && <Nobody isQuiet={isProposed(row)} />}
          {lead?.gone ? <Tagged label={gone(lead, now)} /> : line && <Yellow>{line}</Yellow>}
          {row.askedAt && <Dim>{askedSays(row.askedAt, now)}</Dim>}
          <Bar way={row.way} width="100%" />
          <Holds id={row.id} holds={row.holds} now={now} />
          {asksToAccept(row) && <StartIt id={row.id} n={row.waits?.n} />}
        </VStack>
      }
      endContent={row.stillDays ? <Token size="sm" color="yellow" label={brief(row.moved, now)} /> : <Text type="supporting" color="secondary" hasTabularNumbers>{brief(row.moved, now)}</Text>}
    />
  );
}

function Grow<T>({items, row, isWhole}: {items: T[]; row: (item: T) => ReactNode; isWhole?: boolean}) {
  const drawn = useGrowing(items.length, undefined, isWhole);
  return <List hasDividers density="spacious">{items.slice(0, drawn).map(row)}</List>;
}


function ByProject({goals, filter, now, skew, token}: ListProps & {token: string}) {
  const {isMobile} = useAppShellMobile();
  const [box] = useNarrowerThan(BY_PROJECT_WIDTH);
  const [giving, setGiving] = useState<GoalRow>();
  const leadOf = new Map(goals.byLead.flatMap(g => g.goals.map(id => [id, g.lead] as const)));
  const shown = goals.rows.filter(r => matches(filter, r.text, r.project, r.lead && short(r.lead.agent)));
  // A project whose goals all ended still has its foot to show.
  const hasFoot = (p: GoalProject) => !filter.trim() && (p.reached + (p.dropped ?? 0) > 0 || p.noGoal.open > 0 || (!!goals.writes && !!p.proposals));
  // Every goal ended: leads with none still stand in "By lead".
  if (!goals.rows.length && !goals.projects.some(hasFoot)) return <EmptyState headingLevel={2} isCompact title="No open goal" description="Say in your own words what should be true in the end." />;
  if (!shown.length && !goals.projects.some(hasFoot)) return <EmptyState headingLevel={2} isCompact title="Nothing matches the filter" description="Clear the filter to see everything." />;
  return (
    <>
      {goals.projects.map(project => {
        const {name} = project;
        const rows = shown.filter(r => r.project === name).map(r => ({...r, key: r.id}));
        if (!rows.length && !hasFoot(project)) return null;
        const foot = <ProjectFoot project={project} token={token} now={now} isNew={goals.writes} />;
        const isWhole = rows.some(r => r.id === opened);
        return (
          <VStack key={name} gap={2} ref={box}>
            <HStack gap={3} hAlign="between" vAlign="center" wrap="wrap">
              <Title>{name}</Title>
              {/* No number of the made ones while the hub still reads its book. */}
              <HStack gap={2}>
                {(project.decisions.open > 0 || project.decisions.made !== 0) && (
                  <Button size={isMobile ? 'md' : 'sm'} variant="secondary" href={decisionsAddress(name)} label={project.decisions.made ? `Decisions ${project.decisions.made}` : 'Decisions'} />
                )}
                {project.rules && <Button size={isMobile ? 'md' : 'sm'} variant="secondary" href={rulesAddress(name)} label="Rules" />}
              </HStack>
            </HStack>
            {isMobile || !rows.length ? (
              <Card padding={0}>
                <Grow items={rows} isWhole={isWhole} row={r => <PhoneGoal key={r.id} row={r} lead={r.lead ?? leadOf.get(r.id)} now={now} skew={skew} />} />
                {foot}
              </Card>
            ) : (
              <Sheet
                isRoomy
                filter=""
                isWhole={isWhole}
                rows={rows}
                foot={foot}
                columns={[
                  {key: 'goal', header: 'Goal', width: 340, cell: r => <GoalLink row={r} skew={skew} />},
                  {key: 'lead', header: 'Lead', width: 244, isFixed: true, cell: r => <LeadCell lead={r.lead} noteLine={note(r)} now={now} isQuiet={isProposed(r)} askedAt={r.askedAt} onGive={r.version !== undefined && !isProposed(r) && !r.notAGoal ? () => setGiving(r) : undefined} />},
                  ...numbers<GoalRow & {key: string}>(r => r, now),
                ]}
              />
            )}
          </VStack>
        );
      })}
      {giving && <Give goal={{id: giving.id, lead: giving.lead, words: {version: giving.version!, text: giving.text}}} leads={goals.leads} token={token} onClose={() => setGiving(undefined)} />}
    </>
  );
}

type ListProps = {goals: GoalsBoard; filter: string; paneOf: Paneof; now: number; skew: number};
type LeadRow = {key: string; lead?: Lead; isFirst: boolean; row?: GoalRow; noGoalSince?: string};

/** The same goals by who answers for them, in the hub's order. */
function ByLead({goals, filter, paneOf, now, skew, board}: ListProps & {board: Board}) {
  const {isMobile} = useAppShellMobile();
  const [box] = useNarrowerThan(BY_LEAD_WIDTH);
  const byId = new Map(goals.rows.map(r => [r.id, r]));
  const groups = goals.byLead
    .map((group, at) => {
      const name = group.lead && short(group.lead.agent);
      const rows = group.goals.flatMap(id => byId.get(id) ?? []);
      return {...group, at, rows: matches(filter, name) ? rows : rows.filter(r => matches(filter, r.text, r.project))};
    })
    .filter(g => g.rows.length || (g.noGoalSince !== undefined && matches(filter, g.lead && short(g.lead.agent))));
  if (!groups.length) {
    if (!filter.trim()) return <EmptyState headingLevel={2} isCompact title="No open goal" description="Say in your own words what should be true in the end." />;
    return <EmptyState headingLevel={2} isCompact title="Nothing matches the filter" description="Clear the filter to see everything." />;
  }
  const mark = (lead: Lead) => {
    const state = agentsOf(board)[lead.agent]?.state;
    return <Shape state={markOf(state)} label={state ?? 'not up'} />;
  };
  const noGoal = (since: string) => <Tagged label={`No goal, started ${ago(since, now)}`} />;
  // A proposed goal nobody answers for is no goal that waits for somebody: it stands in a group of
  // its own, below those, as nothing is wrong with it.
  const isAlone = (g: (typeof groups)[number]) => !g.lead || !!g.lead.gone;
  const part = (g: (typeof groups)[number], rows: GoalRow[]) => (rows.length ? [{...g, rows}] : []);
  const unanswered = groups.filter(isAlone).flatMap(g => part(g, g.rows.filter(r => !isProposed(r))));
  const below = [...groups.filter(isAlone).flatMap(g => part(g, g.rows.filter(isProposed))), ...groups.filter(g => !isAlone(g) || !g.rows.length)];
  if (isMobile) {
    // Nobody answers for these: one card, above the leads.
    const nobody = unanswered.flatMap(g => g.rows.map(row => ({row, lead: g.lead})));
    return (
      <VStack gap={3}>
        {nobody.length > 0 && (
          <Card padding={0}>
            <div style={{padding: 'var(--spacing-3)'}}>
              <Heading level={4} accessibilityLevel={2}><span style={{color: 'var(--color-text-yellow)'}}>{`Nobody answers for ${plural(nobody.length, 'goal')}`}</span></Heading>
            </div>
            <Divider />
            <List hasDividers density="spacious">
              {nobody.map(({row, lead}) => <PhoneGoal key={row.id} row={row} lead={lead} now={now} skew={skew} />)}
            </List>
          </Card>
        )}
        {below.map(g => {
          const pane = g.lead && !g.lead.gone ? paneOf(g.lead.agent) : null;
          return (
            <Card key={`${g.at}:${g.rows[0]?.id}`} padding={0}>
              <List hasDividers density="spacious">
                <ListItem
                  align="first-line"
                  startContent={g.lead && !g.lead.gone ? mark(g.lead) : undefined}
                  href={pane ?? undefined}
                  label={g.lead ? <Text type="code" weight="semibold" wordBreak="break-word">{short(g.lead.agent)}</Text> : <Nobody isQuiet={g.rows.every(isProposed)} />}
                  description={g.lead?.gone ? <Tagged label={gone(g.lead, now)} /> : g.noGoalSince ? noGoal(g.noGoalSince) : undefined}
                  endContent={pane ? <HStack gap={1} vAlign="center"><Text type="supporting" color="secondary">Open pane</Text><Icon icon={ChevronRight} color="secondary" size="sm" /></HStack> : undefined}
                />
                {g.rows.map(r => <PhoneGoal key={r.id} row={r} lead={g.lead} now={now} skew={skew} isLeadNamed={false} />)}
              </List>
            </Card>
          );
        })}
      </VStack>
    );
  }
  const rows = [...unanswered, ...below].flatMap((g): LeadRow[] =>
    g.rows.length
      ? g.rows.map((row, i) => ({key: row.id, lead: g.lead, isFirst: i === 0, row}))
      : [{key: `lead:${g.at}`, lead: g.lead, isFirst: true, noGoalSince: g.noGoalSince}],
  );
  return (
    <div ref={box}>
      <Sheet
        isRoomy
        filter=""
        isWhole={rows.some(r => r.row?.id === opened)}
        rows={rows}
        columns={[
        {key: 'lead', header: 'Lead', width: 254, isFixed: true, cell: ({lead, isFirst, row}) =>
          isFirst && (!lead ? <Nobody isQuiet={!!row && isProposed(row)} /> : (
            <HStack gap={2} vAlign="start">
              {!lead.gone && <span style={{paddingTop: 'var(--spacing-0-5)'}}>{mark(lead)}</span>}
              <VStack gap={0.5}>
                <AgentLink agent={lead.agent} color={lead.gone ? 'secondary' : undefined} weight="semibold" />
                {lead.gone && <Tagged label={gone(lead, now)} />}
              </VStack>
            </HStack>
          ))},
        {key: 'goal', header: 'Goal', width: 340, cell: ({row, noGoalSince}) =>
          row ? (
            <VStack gap={0.5}>
              <GoalLink row={row} skew={skew} />
              {!row.lead?.gone && note(row) && <div style={{paddingInlineStart: 'var(--spacing-6)'}}><Yellow>{note(row)!}</Yellow></div>}
            </VStack>
          ) : noGoalSince && noGoal(noGoalSince)},
        ...numbers<LeadRow>(r => r.row, now),
      ]}
    />
    </div>
  );
}

/** Each goal that stands somewhere is in exactly one of the three, or paused (#2576, #3035). */
const sums = ({goals, moving, waiting, stuck, paused}: NonNullable<GoalsBoard['sums']>) =>
  goals ? `${plural(goals, 'goal')}: ${moving} ${moving === 1 ? 'moves' : 'move'}, ${waiting} ${waiting === 1 ? 'waits' : 'wait'} for you, ${stuck} stuck${paused ? `, ${paused} paused` : ''}.` : '';

function summary({counts: c}: GoalsBoard): string {
  const said = [
    c.waits ? `${plural(c.waits, 'thing')} wait${c.waits === 1 ? 's' : ''} for you` : '',
    c.still ? `${plural(c.still, 'goal')} ${c.still === 1 ? 'does' : 'do'} not move` : '',
    c.nobody ? `${c.nobody} ${c.nobody === 1 ? 'has' : 'have'} no lead` : '',
    c.proposed ? plural(c.proposed, 'new goal') : '',
  ].filter(Boolean).join(', ');
  return said && `${said}.`;
}

/** What needs the person stands on top, over all goals and whatever the filter says. */
function InOrder({board, goals, filter, onFilter, token, now, skew, askedAt}: {board: Board; goals: GoalsBoard; filter: string; onFilter: (f: string) => void; token: string; now: number; skew: number; askedAt: number}) {
  const needs = useNeeds(board, token);
  const below = goals.inOrder!.goals.filter(g => g.steps?.length).map(g => g.id);
  const onBelow = (goal: string) => {
    // Its row may be one that the filter hides.
    if (filter) onFilter('');
    goToGoal(goal);
  };
  return (
    <VStack gap={5}>
      <NeedsYou {...needs} below={below} onBelow={onBelow} board={board} token={token} skew={skew} askedAt={askedAt} />
      <GoalsOrder needs={needs.needs} onNeed={key => goToNeed(key, needs.setOpen)} order={goals.inOrder!} rows={goals.rows} filter={filter} token={token} now={now} skew={skew} />
    </VStack>
  );
}

function Lists({board, goals, token, filter, onFilter, view, now, skew, askedAt}: {askedAt: number; board: Board; goals: GoalsBoard; token: string; filter: string; onFilter: (f: string) => void; view: 'projects' | 'leads' | 'order' | 'map'; now: number; skew: number}) {
  const {isMobile} = useAppShellMobile();
  const paneOf = usePanes(token, goals.rows.length > 0);
  // Back from a goal: to the row it was opened from.
  useEffect(() => {
    if (!opened) return;
    // By the address: a table's cell and a phone's row both hold that link.
    document.querySelector<HTMLElement>(`[role=main] a[href="${CSS.escape(goalAddress(opened))}"]`)?.focus();
    opened = null;
  }, []);
  if (!hasGoals(goals)) {
    return (
      <VStack gap={6}>
        <HStack gap={3} hAlign="between" vAlign="center">
          <Heading level={1}>Goals</Heading>
          <TitleStart />
        </HStack>
        <EmptyState headingLevel={2} title="No goals yet" description="A goal is a result you want. Say it once: the fleet splits it into tasks and works until it is reached." actions={<Button label="Start new" variant="primary" icon={<Icon icon={Plus} />} onClick={openStartNew} />} />
        <FirstSteps board={board} hasField={false} />
      </VStack>
    );
  }
  // A hub that offers nothing new has no map: its address shows the projects.
  // An older hub sends no order.
  const shown = (view === 'map' && !goals.writes) || (view === 'order' && !goals.inOrder) ? 'projects' : view;
  const List_ = shown === 'leads' ? ByLead : ByProject;
  return (
    <Page title="Goals" summary={shown === 'map' || !goals.sums ? summary(goals) : shown === 'order' ? `${plural(goals.sums.goals, 'goal')}.` : sums(goals.sums)} filter={filter} onFilter={onFilter}>
      <NewNotes goals={goals} token={token} />
      <HStack gap={2} hAlign="between" wrap="wrap">
        <SegmentedControl label="Show the goals" size={isMobile ? 'lg' : 'md'} style={isMobile ? {minHeight: 44} : undefined} value={shown} onChange={v => void (location.hash = v === 'projects' ? 'goals' : `goals/${v}`)}>
          <SegmentedControlItem style={isMobile ? {minHeight: 44} : undefined} value="projects" label="By project" />
          <SegmentedControlItem style={isMobile ? {minHeight: 44} : undefined} value="leads" label="By lead" />
          {goals.inOrder && <SegmentedControlItem style={isMobile ? {minHeight: 44} : undefined} value="order" label="In order" />}
          {goals.writes && <SegmentedControlItem style={isMobile ? {minHeight: 44} : undefined} value="map" label="Map" />}
        </SegmentedControl>
        {goals.writes && (goals.order?.length ?? 0) > 1 && <OrderOfProjects order={goals.order!} token={token} />}
      </HStack>
      {shown === 'order' ? <InOrder board={board} goals={goals} filter={filter} onFilter={onFilter} token={token} now={now} skew={skew} askedAt={askedAt} /> : shown === 'map' ? <GoalsMap goals={goals} filter={filter} onFilter={onFilter} /> : <List_ board={board} token={token} goals={goals} filter={filter} paneOf={paneOf} now={now} skew={skew} />}
    </Page>
  );
}

// ---- One goal ----

function WaitsForYou({goal, board, token, now, skew, askedAt, paneOf, topped}: {/** What the top of the page says already. */ topped?: {wait?: string; ask?: string}; goal: GoalPage; board: Board; token: string; now: number; skew: number; askedAt: number; paneOf: Paneof}) {
  const {isMobile} = useAppShellMobile();
  const size = isMobile ? ('md' as const) : ('sm' as const);
  const asking = <Shape state="asking" label="waits for you" />;
  const rows: ReactNode[] = [];
  const by = (agent: string, at: string) => `${short(agent)} · ${ago(at, now)}`;
  // Every question listed during this visit: the hub drops an answered one from the goal, and its
  // card, with Undo, stays.
  const listed = useRef(new Set<string>());
  for (const {id} of goal.asks) if (id !== topped?.ask && board.inbox?.some(i => i.id === id && !i.answer)) listed.current.add(id);
  // A card drawn once stays, also when its question becomes the top's: it may be typed in.
  const cards = isMobile ? [] : [...listed.current].filter(id => board.inbox?.some(i => i.id === id));
  for (const {id, holds} of isMobile ? goal.asks : []) {
    const item = board.inbox?.find(i => i.id === id);
    if (!item || item.answer || item.isKept || id === topped?.ask) continue;
    rows.push(
      <ListItem
        key={id}
        align="first-line"
        startContent={asking}
        label={<Words>{item.ask.question}</Words>}
        href={`#inbox/${encodeURIComponent(id)}`}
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
                {holds.url && holds.ref && `, ${holds.ref.slice(holds.ref.indexOf('#'))}`}
                {holds.pr && `, PR #${holds.pr.number}${holds.pr.says ? `: ${holds.pr.says}` : ''}`}
              </Dim>
            )}
          </VStack>
        }
        endContent={<Icon icon={ChevronRight} color="secondary" size="sm" />}
      />,
    );
  }
  for (const {id, what, pr, since, agentGone} of goal.forYou.filter(w => w.id !== topped?.wait && !isStageWait(w.what))) {
    const openPull = pr && <Button size={size} variant="secondary" label={`Open PR #${pr.number}`} href={pr.url} target="_blank" />;
    rows.push(
      <ListItem
        key={id}
        align="first-line"
        startContent={asking}
        label={<Words>{pr ? `Look at PR #${pr.number}: ${what}` : what}</Words>}
        description={
          <VStack gap={1.5} hAlign="start">
            <Dim>{`Since ${day(since)}.${agentGone ? ' Its agent is gone.' : ''}`}</Dim>
            {isMobile && openPull}
          </VStack>
        }
        endContent={isMobile ? undefined : openPull}
      />,
    );
  }
  const {closing, change} = goal;
  if (!rows.length && !cards.length && !closing && !change) return null;
  // "Also" only beside one the top has said, not for that one alone.
  const isTopsAlone = !rows.length && !closing && !change && cards.length === 1 && cards[0] === topped?.ask;
  return (
    <Section title={!goal.waits ? 'Answered' : isTopsAlone ? 'Waits for you' : topped ? 'Also waits for you' : `Waits for you ${goal.waits}`}>
      {change && <ChangeAsked key={change.proposal} goal={goal} change={change} token={token} now={now} />}
      {closing && <CloseAsked key={closing.proposal} goal={goal} closing={closing} token={token} now={now} />}
      {cards.length > 0 && <Asks ids={cards} board={board} token={token} skew={skew} askedAt={askedAt} paneOf={paneOf} />}
      {rows.map((row, at) => (
        <Card key={at} padding={0}>
          <List density="spacious">{row}</List>
        </Card>
      ))}
    </Section>
  );
}

/** "Working", of the agent's state. */
const stateWords = (board: Board, agent: string) => {
  const state = agentsOf(board)[agent]?.state ?? 'not up';
  return state[0]!.toUpperCase() + state.slice(1);
};

function LeadCard({goal, paneOf, now, leads, token, board, isSaidAbove}: {/** The top of the page has the lead's words. */ isSaidAbove: boolean; goal: GoalPage; paneOf: Paneof; now: number; leads: string[]; token: string; board: Board}) {
  const {isMobile} = useAppShellMobile();
  const {lead, behind, said, words} = goal;
  const pane = lead && !lead.gone ? paneOf(lead.agent) : null;
  const [isGive, setGive] = useState(false);
  const isRunning = goal.phase === 'open' || goal.phase === 'closing';
  if (!isRunning && !lead) return null;
  const size = isMobile ? 'md' : 'sm';
  const acts = (pane || isRunning) && (
    <HStack gap={2} wrap="wrap">
      {pane && <Button size={size} variant="secondary" label="Open pane" href={pane} />}
      {isRunning && <Button size={size} variant="secondary" label={lead ? 'Give to another' : 'Give to a lead'} onClick={() => setGive(true)} />}
    </HStack>
  );
  return (
    <Card padding={4}>
      <VStack gap={3}>
        <HStack gap={3} vAlign="center" hAlign="between" wrap="wrap">
          {lead ? (
            <VStack gap={0.5}>
              <HStack gap={2} vAlign="center" wrap="wrap">
                <Text type="code" weight="semibold" color={lead.gone ? 'secondary' : undefined}>{short(lead.agent)}</Text>
                <Token size="sm" label="Goal lead" />
              </HStack>
              {!lead.gone && <Dim>{stateWords(board, lead.agent)}</Dim>}
            </VStack>
          ) : <Words>Nobody answers for this goal yet</Words>}
          {!isMobile && acts}
        </HStack>
        {lead?.gone && <Tagged label={`${gone(lead, now)}: nobody answers for this goal`} />}
        {behind && lead && !lead.gone && behind.works !== words.version && (
          <div style={{borderInlineStart: '3px solid var(--color-text-yellow)', paddingInlineStart: 'var(--spacing-3)'}}>
            <Words>
              {behind.newIn?.length
                ? `Has not confirmed your last change yet: ${behind.newIn.map(({was, now: is}) => `“${was}” is now “${is}”`).join(', ')}.`
                : 'Has not confirmed your last change yet.'}
            </Words>
          </div>
        )}
        {said && !isSaidAbove && (
          <VStack gap={0.5} style={{maxWidth: '75ch'}}>
            <Words>{`“${said.text}”`}</Words>
            <Dim>{ago(said.at, now)}</Dim>
          </VStack>
        )}
        {isMobile && acts}
      </VStack>
      {isGive && <Give goal={goal} leads={leads} token={token} onClose={() => setGive(false)} />}
    </Card>
  );
}

function ProjectLead({lead, paneOf}: {lead: Lead; paneOf: Paneof}) {
  const {isMobile} = useAppShellMobile();
  const pane = paneOf(lead.agent);
  return (
    <Card padding={4}>
      <HStack gap={3} vAlign="center" hAlign="between" wrap="wrap">
        <VStack gap={0.5}>
          <HStack gap={2} vAlign="center" wrap="wrap">
            <Text type="code" weight="semibold">{short(lead.agent)}</Text>
            <Token size="sm" label="Project lead" />
          </HStack>
        </VStack>
        {pane && <Button size={isMobile ? 'md' : 'sm'} variant="secondary" label="Open pane" href={pane} />}
      </HStack>
    </Card>
  );
}

const ROLES = [['source', 'Source', 'blue'], ['related', 'Related', 'default']] as const;

/** A row for each role that has links. Only a web address is a link, whatever the fold took. */
function Links({links}: {links: GoalPage['links']}) {
  const {isMobile} = useAppShellMobile();
  const shown = links?.filter(l => webUrl(l.url)) ?? [];
  if (!shown.length) return null;
  const rows = ROLES.map(([role, label, color]) => ({role, label, color, of: shown.filter(l => (l.role ?? 'related') === role)})).filter(r => r.of.length);
  return (
    <Section title={`Links ${shown.length}`}>
      <Card padding={0}>
        <List hasDividers density="balanced">
          {rows.map(r => (
            <ListItem
              key={r.role}
              label={
                <HStack gap={3} vAlign="center" wrap="wrap">
                  <Token size="sm" color={r.color} label={r.label} />
                  {r.of.map(l => (
                    <Text key={l.url} wordBreak="break-word"><ExtLink href={l.url} style={isMobile ? TALL : undefined}>{l.title || l.url}</ExtLink></Text>
                  ))}
                </HStack>
              }
            />
          ))}
        </List>
      </Card>
    </Section>
  );
}

/** What waits for somebody else than the person. One nobody follows says where to turn (C7). */
function WaitsForOthers({goal, paneOf, leads, token}: {goal: GoalPage; paneOf: Paneof; leads: string[]; token: string}) {
  const {isMobile} = useAppShellMobile();
  const [isGive, setGive] = useState(false);
  const {others, projectLead} = goal;
  if (!others.length) return null;
  const pane = projectLead && !projectLead.gone ? paneOf(projectLead.agent) : null;
  const size = isMobile ? ('md' as const) : ('sm' as const);
  const canGive = goal.phase === 'open' || goal.phase === 'closing';
  return (
    <Section title="Waits for others">
      <Card padding={0}>
        <List hasDividers density="balanced">
          {others.map(o => (
            <ListItem
              key={o.id}
              align="first-line"
              startContent={<Shape state="idle" label="waits" />}
              label={<Words>{o.what}</Words>}
              description={
                <VStack gap={1.5} hAlign="start">
                  <Dim>{`waits for ${o.on} since ${day(o.since)}${o.followed === false ? ', nobody follows it' : ''}`}</Dim>
                  {o.followed === false && (pane
                    ? <Button size={size} variant="secondary" label="Ask the project lead" href={pane} />
                    : canGive && <Button size={size} variant="secondary" label="Give to a lead" onClick={() => setGive(true)} />)}
                </VStack>
              }
            />
          ))}
        </List>
      </Card>
      {isGive && <Give goal={goal} leads={leads} token={token} onClose={() => setGive(false)} />}
    </Section>
  );
}

/** What the agents wrote to each other, folded at the foot of the page (#2918). */
function BetweenAgents({goal, board, token, now, skew, askedAt}: {goal: GoalPage; board: Board; token: string; now: number; skew: number; askedAt: number}) {
  const {isMobile} = useAppShellMobile();
  // One answered during this visit stays, with its Undo, though the hub drops it from the goal.
  const listed = useRef(new Map<string, string>());
  for (const b of goal.between ?? []) listed.current.set(b.id, b.since);
  for (const d of goal.decided ?? []) listed.current.set(d.id, d.at);
  const times = [...listed.current.values()];
  if (!times.length) return null;
  const last = times.reduce((a, b) => (Date.parse(a) > Date.parse(b) ? a : b));
  const many = plural(times.length, 'message');
  return (
    <Card padding={3}>
      <Collapsible defaultIsOpen={false} trigger={<Text>{isMobile ? `Between the agents: ${many}` : `What the agents wrote to each other: ${many}, last ${ago(last, now)}`}</Text>}>
        <VStack gap={6} paddingBlockStart={3}>
          <BetweenLeads between={goal.between} board={board} skew={skew} askedAt={askedAt} />
          <DecidedByLeads decided={goal.decided} project={goal.project} writes={goal.writes} token={token} now={now} />
        </VStack>
      </Collapsible>
    </Card>
  );
}

/** In the version line's place on a proposed goal: who proposed it, and what can be said to it. */
function ProposedLine({goal, row, token, now, skew, onReword}: {goal: GoalPage; row?: GoalRow; token: string; now: number; skew: number; onReword: () => void}) {
  const {isMobile} = useAppShellMobile();
  const size = isMobile ? ('md' as const) : ('sm' as const);
  const not = useNotAGoal(goal.id, row);
  if (not.away) return <NotAGoalLine id={goal.id} {...not} skew={skew} />;
  // Written already, and this page's own copy of the goal is a moment older.
  if (!row) return <Text type="supporting" color="secondary" display="block">Not a goal any more.</Text>;
  const by = short(goal.words.by);
  const checked = goal.steps?.find(s => s.is === 'checked' && s.mark === 'done')?.by;
  return (
    <VStack gap={2}>
      <HStack gap={3} vAlign="center" wrap="wrap">
        <Proposed />
        <Text display="block">{`by ${by === 'coordinator' ? 'the coordinator' : by}, ${ago(goal.words.at, now)}${checked ? `, checked by ${short(checked)}` : ''}`}</Text>
        <HStack gap={2} wrap="wrap">
          <Accept key={goal.words.version} goal={goal} token={token} />
          <Button size={size} variant="secondary" label="Reword" onClick={onReword} />
          <Button size={size} variant="secondary" label="Not a goal" onClick={() => sayNotAGoal(goal.id, goal.words.text)} />
        </HStack>
      </HStack>
      {not.mine?.phase === 'failed' && <Banner status="error" title={`Not saved: ${not.mine.error}`} endContent={<Button size={size} variant="primary" label="Try again" onClick={() => sayNotAGoal(goal.id, goal.words.text)} />} />}
    </VStack>
  );
}

/** "Goals / project", and on a phone a press back. */
function OneGoal({id, board, token, now, skew, askedAt}: {id: string; board: Board; token: string; now: number; skew: number; askedAt: number}) {
  const {isMobile} = useAppShellMobile();
  const path = GOAL_PATHS.goal(id);
  const goal = useAsked<GoalPage>(path, token, 3000);
  const paneOf = usePanes(token, goal !== null);
  const top = useRef<HTMLDivElement>(null);
  const isDrawn = goal !== null;
  // By the goal alone: accepted or ended elsewhere, the window and what is typed in it stay.
  const [isReword, setReword] = useState(false);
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
        {askStatus(path, token) === 404 ? (
          <EmptyState headingLevel={1} title="There is no such goal" description="The hub has no goal at this address." />
        ) : isSettled(path, token) ? (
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
  const isRunning = goal.phase === 'open' || goal.phase === 'closing';
  const top_ = isRunning ? topOf(goal, board, now, null) : undefined;
  // Where the top asks for the yes to the words, the one button is there.
  const isAcceptAbove = top_?.action === 'accept';
  return (
    <VStack gap={6}>
      <VStack gap={3}>
        <Crumb
          project={goal.project}
          end={
            <HStack gap={2}>
              {goal.rules && <Button size={isMobile ? 'md' : 'sm'} variant="secondary" label="Rules" href={rulesAddress(goal.project)} />}
              {(goal.phase === 'open' || goal.phase === 'closing') && <Button size={isMobile ? 'md' : 'sm'} variant="secondary" label="Reword" onClick={() => setReword(true)} />}
              {goal.versions > 1 && <Button size={isMobile ? 'md' : 'sm'} variant="secondary" label="History" href={`${goalAddress(id)}/history`} />}
              <ChangeGoal goal={goal} projects={board.goals!.projects.map(p => p.name)} token={token} />
            </HStack>
          }
        />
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
          {goal.phase === 'proposed' ? <ProposedLine goal={goal} row={board.goals!.rows.find(r => r.id === id)} token={token} now={now} skew={skew} onReword={() => setReword(true)} /> : (isEnded || (words.canAccept && !isAcceptAbove)) && (
            <HStack gap={3} vAlign="center" wrap="wrap">
              {isEnded && <Token size="sm" color={goal.phase === 'dropped' ? 'default' : 'green'} label={goal.phase === 'reached' ? 'Reached' : 'Dropped'} />}
              {!isEnded && <Text display="block">Not accepted by you yet</Text>}
              {words.canAccept && <Accept key={words.version} goal={goal} token={token} />}
              {isEnded && <Reopen goal={goal} token={token} />}
            </HStack>
          )}
          {isEnded && goal.ended && <EndedLine ended={goal.ended} />}
        </VStack>
      </VStack>
      {goal.phase === 'open' && <GoalStages goal={goal} token={token} />}
      {isRunning && !stagesAsk(goal) && <GoalTop goal={goal} board={board} now={now} paneOf={paneOf} leads={board.goals!.leads} token={token} />}
      <WaitsForYou goal={goal} board={board} token={token} now={now} skew={skew} askedAt={askedAt} paneOf={paneOf} topped={top_?.said} />
      {(goal.phase !== 'proposed' || goal.tasks.length > 0) && <GoalWay goal={goal} board={board} now={now} under={isEnded ? undefined : goal.id} token={token} />}
      {isRunning && <GoalTalk id={goal.id} lead={goal.lead} state={goal.lead && agentsOf(board)[goal.lead.agent]?.state} pane={goal.lead && !goal.lead.gone ? paneOf(goal.lead.agent) : null} token={token} skew={skew} />}
      <GoalDecisions project={goal.project} decisions={goal.decisions} all={goal.decisionsAll} failed={goal.decisionsFailed} token={token} />
      <div style={{display: 'grid', gridTemplateColumns: isMobile ? 'minmax(0, 1fr)' : 'repeat(2, minmax(0, 1fr))', gap: 'var(--spacing-6)', alignItems: 'start'}}>
        {(isRunning || goal.lead || goal.projectLead) && (
          <Section title="Who answers">
            <LeadCard goal={goal} paneOf={paneOf} now={now} leads={board.goals!.leads} token={token} board={board} isSaidAbove={!!top_?.hasSaid} />
            {goal.projectLead && <ProjectLead lead={goal.projectLead} paneOf={paneOf} />}
          </Section>
        )}
        <Links links={goal.links} />
      </div>
      <WaitsForOthers goal={goal} paneOf={paneOf} leads={board.goals!.leads} token={token} />
      <BetweenAgents goal={goal} board={board} token={token} now={now} skew={skew} askedAt={askedAt} />
      {isReword && <Reword goal={goal} token={token} onClose={() => setReword(false)} />}
    </VStack>
  );
}

/** The decisions page, with the panes its cards link to. */
function DecisionsFor(props: {project: string; isByLeads?: boolean; board: Board; token: string; skew: number; askedAt: number}) {
  const paneOf = usePanes(props.token, true);
  return <DecisionsPage {...props} paneOf={paneOf} />;
}

export function GoalsTab({board, filter, onFilter, token, card, skew, askedAt}: TabProps) {
  const {goals} = board;
  // The board says what became of a held "Not a goal": the same rule as for an answer.
  useEffect(() => {
    if (!goals) return;
    const held = (id: string) => goals.rows.find(r => r.id === id)?.notAGoal;
    // The hub says that it holds one, not in which words: a press whose reply was lost is that one.
    notGoal.seen(Object.entries(notGoal.get()).map(([id, mine]) => ({id, pending: held(id) && {...held(id), answer: mine.answer, approve: false}}) as unknown as Item), askedAt ?? 0);
  }, [goals, askedAt]);
  const now = Date.now() + skew;
  const to = route(card);
  useAtHeading(to.page === 'projects' ? to.at : undefined);
  if (!goals) {
    return (
      <VStack gap={6}>
        <HStack gap={3} hAlign="between" vAlign="center">
          <Heading level={1}>Goals</Heading>
          <TitleStart />
        </HStack>
        <EmptyState headingLevel={2} title="This hub is older than goals" description="Update it to see them." />
      </VStack>
    );
  }
  if (to.page === 'proposals') return <ProposalsPage key={to.project} project={to.project} token={token} now={now} />;
  if (to.page === 'decisions') return <DecisionsFor key={`${to.project} ${to.isByLeads}`} project={to.project} isByLeads={to.isByLeads} board={board} token={token} skew={skew} askedAt={askedAt ?? 0} />;
  if (to.page === 'notes') return <NotesPage token={token} />;
  if (to.page === 'none') return <WorkWithNoGoal key={to.project} project={to.project} token={token} now={now} />;
  if (to.page === 'history') return <OneHistory key={to.id} id={to.id} token={token} />;
  if (to.page === 'goal') return <OneGoal key={to.id} id={to.id} board={board} token={token} now={now} skew={skew} askedAt={askedAt ?? 0} />;
  return <Lists board={board} goals={goals} token={token} filter={filter} onFilter={onFilter} view={to.page === 'leads' || to.page === 'map' || to.page === 'order' ? to.page : 'projects'} now={now} skew={skew} askedAt={askedAt ?? 0} />;
}
