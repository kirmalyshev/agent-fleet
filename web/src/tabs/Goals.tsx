// The Goals tab (#2130): the goals by project and by lead, and one goal. The hub counts and
// decides (`goals.ts`); this draws it.
import {useCallback, useEffect, useRef, useState, type ReactNode} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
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
import {ChevronDown, ChevronRight, ChevronUp, Plus} from 'lucide-react';
import type {Board} from '../board.ts';
import {FirstSteps} from '../FirstSteps.tsx';
import {GOAL_PATHS, hasGoals, type GoalPage, type GoalProject, type GoalRow, type GoalsBoard, type GoalTask, type Lead} from '../goals.ts';
import {ago, brief, day, goalAddress, headed, matches, plural, route, rulesAddress, short} from '../goalsView.ts';
import {usePanes} from '../OpenPane.tsx';
import {Page} from '../Page.tsx';
import {openStartNew, TitleStart} from '../StartNew.tsx';
import {markOf} from '../StateMark.tsx';
import {isSettled, useAsked} from '../useAsked.ts';
import {useGrowing} from '../useGrowing.ts';
import {Accept, AddLink, ChangeAsked, ChangeGoal, CloseAsked, Give, Reopen, Reword, TaskGoal} from './GoalActs.tsx';
import {ProjectFoot} from './ProjectFoot.tsx';
import {WorkWithNoGoal} from './NoGoal.tsx';
import {OneHistory} from './History.tsx';
import {GoalsMap} from './GoalsMap.tsx';
import {OrderOfProjects} from './ProjectOrder.tsx';
import {ProposalsPage} from './Proposals.tsx';
import {BetweenLeads, DecidedByLeads, Steps} from './GoalLeads.tsx';
import {NewNotes, NotesPage} from './Notes.tsx';
import {NotAGoalLine, useNotAGoal} from './NotAGoal.tsx';
import {notGoal, sayNotAGoal} from '../goalNo.ts';
import {ExtLink} from '../ExtLink.tsx';
import {webUrl} from '../inbox.ts';
import type {Item} from '../inbox.ts';
import {Banner} from '@astryxdesign/core/Banner';
import {Asks, decisionsAddress, DecisionsPage, GoalDecisions} from './Decisions.tsx';
import {agentsOf, Crumb, Dim, isProposed, markedAs, SAYS, Section, Shape, Tagged, TALL, TaskRow, Title, Words, Yellow, type Paneof, useAtHeading} from './goalParts.tsx';
import {Sheet, type Column} from './Sheet.tsx';
import type {TabProps} from './tab.ts';

/** The goal opened last: coming Back, the focus returns to it. */
let opened: string | null = null;


const AgentName = ({agent, to, isGone, isStrong}: {agent: string; to: string | null; isGone?: boolean; isStrong?: boolean}) => {
  const name = <Text type="code" weight={isStrong ? 'semibold' : undefined} color={isGone ? 'secondary' : undefined} wordBreak="break-word">{short(agent)}</Text>;
  return to ? <Link href={to}>{name}</Link> : name;
};

/** The tag of a lead that is gone; how long, where the hub knows. */
const gone = (lead: Lead, now: number) => (lead.goneSince ? `Gone for ${brief(lead.goneSince, now)}` : 'Gone');
const asksToAccept = (row: GoalRow) => isProposed(row) && !row.notAGoal;
const Proposed = () => <Token size="sm" label="New goal" />;
const Nobody = ({isQuiet}: {isQuiet: boolean}) => (isQuiet ? <Dim>Nobody yet</Dim> : <Tagged label="Nobody yet" />);

/** What a row says of the lead's words: one line, the older version first. */
function note({behind, notLooked}: GoalRow): string | null {
  if (behind) return 'has not confirmed your last change yet';
  return notLooked ? `${plural(notLooked.tasks, 'task')} not checked against your change` : null;
}
/** What waits for the person, in orange; "Start it?" of a new goal stands apart. */
const waitsSays = ({waits, notAGoal}: GoalRow) => (notAGoal || !waits?.n ? '' : waits.ask === 'close' ? 'Close it?' : waits.ask === 'change' ? 'Change it?' : String(waits.n));

/** `onGive` opens the goal page's window, where nobody answers for the goal (#2881). */
function LeadCell({lead, noteLine, paneOf, now, isQuiet, askedAt, onGive}: {lead?: Lead; noteLine: string | null; paneOf: Paneof; now: number; isQuiet: boolean; askedAt?: string; onGive?: () => void}) {
  const asked = askedAt && <Dim>{askedSays(askedAt, now)}</Dim>;
  const give = onGive && (!lead || lead.gone) && <Button size="sm" variant="secondary" label={lead ? 'Give to another' : 'Give to a lead'} onClick={onGive} />;
  if (!lead) return <VStack gap={1} hAlign="start"><Nobody isQuiet={isQuiet} />{asked}{give}</VStack>;
  return (
    <VStack gap={1} hAlign="start">
      <AgentName agent={lead.agent} to={lead.gone ? null : paneOf(lead.agent)} isGone={!!lead.gone} />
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

const stillSays = (days: number) => `Has not moved for ${days} days`;

const Moved = ({row, now}: {row: GoalRow; now: number}) =>
  row.stillDays ? <Token size="sm" color="yellow" label={`${row.stillDays} days ago`} /> : <Text color="secondary" hasTabularNumbers textWrap="nowrap">{ago(row.moved, now)}</Text>;

/** A goal's words, the link to it, cut after two lines in a table. `isCut`: the table is. */
function GoalLink({row, skew, isCut}: {row: GoalRow; skew: number; isCut?: boolean}) {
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
          <NotAGoalLine id={row.id} {...not} skew={skew} />
          {isCut && !!row.stillDays && <Tagged label={stillSays(row.stillDays)} />}
        </VStack>
      </StackItem>
    </HStack>
  );
}

const numbers = <T,>(row: (item: T) => GoalRow | undefined, now: number): Column<T & {key: string}>[] => [
  {key: 'waits', header: 'Waits for you', width: 120, isFixed: true, end: true, cell: item => {
    const r = row(item);
    if (!r) return null;
    const waits = waitsSays(r);
    const starts = asksToAccept(r);
    // Each is answered on the goal's page.
    return (waits || starts) && (
      <Text weight="semibold">
        <Link href={goalAddress(r.id)} type="inherit" hasUnderline>
          <span style={{color: 'var(--color-text-orange)'}}>{waits}</span>
          {starts && `${waits ? ' · ' : ''}Start it?`}
        </Link>
      </Text>
    );
  }},
  {key: 'done', header: 'Tasks done', width: 104, isFixed: true, end: true, cell: item => {
    const r = row(item);
    if (!r) return null;
    return (
      <VStack gap={0.5} hAlign="end">
        {r.tasks.all ? <Text hasTabularNumbers>{`${r.tasks.done} of ${r.tasks.all}`}</Text> : <Text color="secondary">No task yet</Text>}
        {!!r.tasks.blocked && <Text type="supporting" color="secondary" hasTabularNumbers>{`${r.tasks.blocked} blocked`}</Text>}
      </VStack>
    );
  }},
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
          <Dim>
            {!!waitsSays(row) && (
              <span style={{color: 'var(--color-text-orange)', fontWeight: 600}}>{row.waits!.ask && !isProposed(row) ? waitsSays(row) : `${row.waits!.n} wait${row.waits!.n === 1 ? 's' : ''} for you`}</span>
            )}
            {asksToAccept(row) && <span style={{color: 'var(--color-text-primary)', fontWeight: 600}}>{`${waitsSays(row) ? ' · ' : ''}Start it?`}</span>}
            {[waitsSays(row) || asksToAccept(row) ? '' : null, row.tasks.all ? `${row.tasks.done} of ${row.tasks.all} done` : 'No task yet', row.tasks.blocked ? `${row.tasks.blocked} blocked` : null].filter(s => s !== null).join(' · ')}
          </Dim>
          {!!row.stillDays && <Tagged label={stillSays(row.stillDays)} />}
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


function ByProject({goals, filter, paneOf, now, skew, token}: ListProps & {token: string}) {
  const {isMobile} = useAppShellMobile();
  const [box, isCut] = useNarrowerThan(BY_PROJECT_WIDTH);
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
                  {key: 'goal', header: 'Goal', width: 340, cell: r => <GoalLink row={r} skew={skew} isCut={isCut} />},
                  {key: 'lead', header: 'Lead', width: 244, isFixed: true, cell: r => <LeadCell lead={r.lead} noteLine={note(r)} paneOf={paneOf} now={now} isQuiet={isProposed(r)} askedAt={r.askedAt} onGive={r.version !== undefined && !isProposed(r) && !r.notAGoal ? () => setGiving(r) : undefined} />},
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
  const [box, isCut] = useNarrowerThan(BY_LEAD_WIDTH);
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
                <AgentName agent={lead.agent} to={lead.gone ? null : paneOf(lead.agent)} isGone={!!lead.gone} isStrong />
                {lead.gone && <Tagged label={gone(lead, now)} />}
              </VStack>
            </HStack>
          ))},
        {key: 'goal', header: 'Goal', width: 340, cell: ({row, noGoalSince}) =>
          row ? (
            <VStack gap={0.5}>
              <GoalLink row={row} skew={skew} isCut={isCut} />
              {!row.lead?.gone && note(row) && <div style={{paddingInlineStart: 'var(--spacing-6)'}}><Yellow>{note(row)!}</Yellow></div>}
            </VStack>
          ) : noGoalSince && noGoal(noGoalSince)},
        ...numbers<LeadRow>(r => r.row, now),
      ]}
    />
    </div>
  );
}

function summary({counts: c}: GoalsBoard): string {
  const said = [
    c.waits ? `${plural(c.waits, 'thing')} wait${c.waits === 1 ? 's' : ''} for you` : '',
    c.still ? `${plural(c.still, 'goal')} ${c.still === 1 ? 'does' : 'do'} not move` : '',
    c.nobody ? `${c.nobody} ${c.nobody === 1 ? 'has' : 'have'} no lead` : '',
    c.proposed ? plural(c.proposed, 'new goal') : '',
  ].filter(Boolean).join(', ');
  return said && `${said}.`;
}

function Lists({board, goals, token, filter, onFilter, view, now, skew}: {board: Board; goals: GoalsBoard; token: string; filter: string; onFilter: (f: string) => void; view: 'projects' | 'leads' | 'map'; now: number; skew: number}) {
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
  const shown = view === 'map' && !goals.writes ? 'projects' : view;
  const List_ = shown === 'leads' ? ByLead : ByProject;
  return (
    <Page title="Goals" summary={summary(goals)} filter={filter} onFilter={onFilter}>
      <NewNotes goals={goals} token={token} />
      <HStack gap={2} hAlign="between" wrap="wrap">
        <SegmentedControl label="Show the goals" size={isMobile ? 'lg' : 'md'} style={isMobile ? {minHeight: 44} : undefined} value={shown} onChange={v => void (location.hash = v === 'projects' ? 'goals' : `goals/${v}`)}>
          <SegmentedControlItem style={isMobile ? {minHeight: 44} : undefined} value="projects" label="By project" />
          <SegmentedControlItem style={isMobile ? {minHeight: 44} : undefined} value="leads" label="By lead" />
          {goals.writes && <SegmentedControlItem style={isMobile ? {minHeight: 44} : undefined} value="map" label="Map" />}
        </SegmentedControl>
        {goals.writes && (goals.order?.length ?? 0) > 1 && <OrderOfProjects order={goals.order!} token={token} />}
      </HStack>
      {shown === 'map' ? <GoalsMap goals={goals} filter={filter} onFilter={onFilter} /> : <List_ board={board} token={token} goals={goals} filter={filter} paneOf={paneOf} now={now} skew={skew} />}
    </Page>
  );
}

// ---- One goal ----

function WaitsForYou({goal, board, token, now, skew, askedAt, paneOf}: {goal: GoalPage; board: Board; token: string; now: number; skew: number; askedAt: number; paneOf: Paneof}) {
  const {isMobile} = useAppShellMobile();
  const size = isMobile ? ('md' as const) : ('sm' as const);
  const asking = <Shape state="asking" label="waits for you" />;
  const rows: ReactNode[] = [];
  const by = (agent: string, at: string) => `${short(agent)} · ${ago(at, now)}`;
  // Every question listed during this visit: the hub drops an answered one from the goal, and its
  // card, with Undo, stays.
  const listed = useRef(new Set<string>());
  for (const {id} of goal.asks) if (board.inbox?.some(i => i.id === id && !i.answer)) listed.current.add(id);
  const cards = isMobile ? [] : [...listed.current].filter(id => board.inbox?.some(i => i.id === id));
  for (const {id, holds} of isMobile ? goal.asks : []) {
    const item = board.inbox?.find(i => i.id === id);
    if (!item || item.answer || item.isKept) continue;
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
  for (const {id, what, pr, since, agentGone} of goal.forYou) {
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
  return (
    <Section title={goal.waits ? `Waits for you ${goal.waits}` : 'Answered'}>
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

function LeadCard({goal, paneOf, now, leads, token, board}: {goal: GoalPage; paneOf: Paneof; now: number; leads: string[]; token: string; board: Board}) {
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
              {!lead.gone && <Dim>{`Answers for this goal. ${stateWords(board, lead.agent)}`}</Dim>}
            </VStack>
          ) : <Words>Nobody answers for this goal yet</Words>}
          {!isMobile && acts}
        </HStack>
        {lead?.gone && <Tagged label={`${gone(lead, now)}: nobody answers for this goal`} />}
        {behind && lead && !lead.gone && (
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
        {isMobile && acts}
      </VStack>
      {isGive && <Give goal={goal} leads={leads} token={token} onClose={() => setGive(false)} />}
    </Card>
  );
}

function ProjectLead({lead, project, paneOf}: {lead: Lead; project: string; paneOf: Paneof}) {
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
          <Dim>{`Answers questions about ${project}`}</Dim>
        </VStack>
        {pane && <Button size={isMobile ? 'md' : 'sm'} variant="secondary" label="Open pane" href={pane} />}
      </HStack>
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

const ROLES = [['source', 'Source', 'blue'], ['related', 'Related', 'default']] as const;

/** A row for each role that has links. Only a web address is a link, whatever the fold took. */
function Links({links, goal, writes, token}: {links: GoalPage['links']; goal: string; writes?: boolean; token: string}) {
  const {isMobile} = useAppShellMobile();
  const [isAdding, setAdding] = useState(false);
  const shown = links?.filter(l => webUrl(l.url)) ?? [];
  // Where one can be added, the heading stands for the first one too.
  if (!shown.length && !writes) return null;
  const rows = ROLES.map(([role, label, color]) => ({role, label, color, of: shown.filter(l => (l.role ?? 'related') === role)})).filter(r => r.of.length);
  return (
    <Section title={`Links ${shown.length}`} end={writes && <Button size={isMobile ? 'md' : 'sm'} variant="secondary" label="Add a link" onClick={() => setAdding(true)} />}>
      {isAdding && <AddLink goal={goal} token={token} onClose={() => setAdding(false)} />}
      {rows.length > 0 && (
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
      )}
    </Section>
  );
}

/** What waits for somebody else than the person: shown, with nothing to press. */
function WaitsForOthers({others}: {others: GoalPage['others']}) {
  if (!others.length) return null;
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
              description={<Dim>{`waits for ${o.on} since ${day(o.since)}${o.followed === false ? ', nobody follows it' : ''}`}</Dim>}
            />
          ))}
        </List>
      </Card>
    </Section>
  );
}

const KINDS = [['blocked', 'Blocked', 'stuck'], ['working', 'In work', 'working'], ['todo', 'Not started', 'idle'], ['done', 'Done', 'done']] as const;
/** How many of a group show before "n more". */
const CAP = 5;

/** `goal`: the one they are under, where it has not ended. */
function Tasks({tasks, lead, board, paneOf, now, goal, token}: {tasks: GoalTask[]; lead?: Lead; board: Board; paneOf: Paneof; now: number; goal?: string; token: string}) {
  const {isMobile} = useAppShellMobile();
  const [hasAgents, setAgents] = useState(false);
  const [open, setOpen] = useState<Partial<Record<GoalTask['kind'], boolean>>>({});
  const others = board.goals!.rows.filter(r => r.id !== goal);
  const agents = new Set(tasks.flatMap(t => t.agents?.map(a => a.agent) ?? [])).size;
  return (
    <Section
      title="Tasks"
      end={agents > 0 && (
        <Button size={isMobile ? 'md' : 'sm'} variant="secondary" aria-pressed={hasAgents} label={hasAgents ? 'Hide agents' : `Show ${plural(agents, 'agent')}`} icon={<Icon icon={hasAgents ? ChevronUp : ChevronDown} />} onClick={() => setAgents(!hasAgents)} />
      )}>
      <div data-tasks="" tabIndex={-1} style={{outline: 'none'}}>
      <Card padding={0}>
        {!tasks.length && <EmptyState headingLevel={3} isCompact title={goal ? 'No task yet' : 'No task'} description={goal && (lead ? `${short(lead.agent)} makes the tasks.` : 'The coordinator is choosing a lead. The lead makes the tasks.')} />}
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
              {shown.length > 0 && <Grow items={shown} row={t => <TaskRow key={t.id} t={t} mark={mark} says={title} agents={hasAgents ? board : undefined} paneOf={paneOf} now={now} act={goal && t.kind !== 'done' ? <TaskGoal task={t} goals={others} token={token} /> : undefined} />} />}
              {of.length > shown.length && (
                <List density="spacious">
                  <ListItem label={<Text color="secondary">{kind === 'done' ? `Done ${of.length}` : `${of.length - shown.length} more`}</Text>} endContent={<Icon icon={ChevronDown} color="secondary" size="sm" />} onClick={() => setOpen({...open, [kind]: true})} />
                </List>
              )}
            </VStack>
          );
        })}
      </Card>
      </div>
    </Section>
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
  return (
    <VStack gap={2}>
      <HStack gap={3} vAlign="center" wrap="wrap">
        <Proposed />
        <Text display="block">{`by ${by === 'coordinator' ? 'the coordinator' : by}, ${ago(goal.words.at, now)}`}</Text>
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
          {goal.phase === 'proposed' ? <ProposedLine goal={goal} row={board.goals!.rows.find(r => r.id === id)} token={token} now={now} skew={skew} onReword={() => setReword(true)} /> : (
            <HStack gap={3} vAlign="center" wrap="wrap">
              <Token size="sm" color={goal.phase === 'dropped' ? 'default' : 'green'} label={goal.phase === 'reached' ? 'Reached' : goal.phase === 'dropped' ? 'Dropped' : 'Open'} />
              <Text display="block">
                <b>{`Version ${words.version}`}</b>
                {`, ${words.version > 1 ? 'changed' : 'written'} by ${short(words.by)} ${ago(words.at, now)}${words.accepted ? ', you said yes' : words.canAccept ? ', not accepted by you yet' : ''}`}
              </Text>
              {words.canAccept && <Accept key={words.version} goal={goal} token={token} />}
              {isEnded && <Reopen goal={goal} token={token} />}
            </HStack>
          )}
        </VStack>
      </VStack>
      {!isMobile && <Steps steps={goal.steps} />}
      <WaitsForYou goal={goal} board={board} token={token} now={now} skew={skew} askedAt={askedAt} paneOf={paneOf} />
      {isMobile && <Steps steps={goal.steps} />}
      <div style={{display: 'grid', gridTemplateColumns: isMobile ? 'minmax(0, 1fr)' : 'repeat(2, minmax(0, 1fr))', gap: 'var(--spacing-6)', alignItems: 'start'}}>
        <VStack gap={6} style={{minWidth: 0}}>
          <BetweenLeads between={goal.between} board={board} skew={skew} askedAt={askedAt} />
          <DecidedByLeads decided={goal.decided} project={goal.project} writes={goal.writes} token={token} now={now} />
        </VStack>
        <VStack gap={6} style={{minWidth: 0}}>
          <Section title="Who answers">
            <LeadCard goal={goal} paneOf={paneOf} now={now} leads={board.goals!.leads} token={token} board={board} />
            {goal.projectLead && <ProjectLead lead={goal.projectLead} project={goal.project} paneOf={paneOf} />}
          </Section>
          <Links links={goal.links} goal={goal.id} writes={goal.writes} token={token} />
        </VStack>
      </div>
      <Facts goal={goal} now={now} />
      <WaitsForOthers others={goal.others} />
      {isReword && <Reword goal={goal} token={token} onClose={() => setReword(false)} />}
      <Tasks tasks={goal.tasks} lead={goal.lead} board={board} paneOf={paneOf} now={now} goal={isEnded ? undefined : goal.id} token={token} />
      <GoalDecisions project={goal.project} decisions={goal.decisions} all={goal.decisionsAll} failed={goal.decisionsFailed} token={token} />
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
  return <Lists board={board} goals={goals} token={token} filter={filter} onFilter={onFilter} view={to.page === 'leads' || to.page === 'map' ? to.page : 'projects'} now={now} skew={skew} />;
}
