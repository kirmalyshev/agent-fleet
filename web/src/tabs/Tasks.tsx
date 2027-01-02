import {createContext, useContext, useEffect, useMemo, useRef, useState} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Collapsible} from '@astryxdesign/core/Collapsible';
import {Button} from '@astryxdesign/core/Button';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {MultiSelector} from '@astryxdesign/core/MultiSelector';
import {proportional, Table, useTableSortable, type TableColumn} from '@astryxdesign/core/Table';
import {Heading, Text} from '@astryxdesign/core/Text';
import {readAddress} from '../address.ts';
import {AgentLink, useRunsOn} from '../agentLink.tsx';
import {age, taskState, TERMINAL, type Board} from '../board.ts';
import {ForGoal} from '../ForGoal.tsx';
import type {KTask} from '../kanban.ts';
import {Cell, State, Tag} from '../Cells.tsx';
import {shortId} from '../findings.ts';
import {waitWords} from '../waits.ts';
import {opened} from '../opened.ts';
import {Page} from '../Page.tsx';
import {count, offWords, partialWords, priceNote, type Sum} from '../tokens.ts';
import {gateRows, taskChoices, taskRows, type GateRow, type TaskRow} from '../tables.ts';
import {FACETS, NO_OWNER, NO_VIEW, readView, stateWord, taskAddress, viewAddress, type Facet, type SortKey, type TaskView} from '../taskView.ts';
import {useGrowing} from '../useGrowing.ts';
import {Members} from './marks.tsx';
import type {TabProps} from './tab.ts';
import {TaskPage} from './TaskPage.tsx';
import {OlderWait, useOlder} from '../older.tsx';

type Row = TaskRow & Record<string, unknown>;
type Run = GateRow & Record<string, unknown>;

/** What a task used, over the 90 days kept: output, and all input under it. */
const used = (sum: Sum, isOneLine = false) => {
  const out = `${count(sum.output)} out${sum.partial?.length ? ' *' : ''}`;
  const all = `${count(sum.input)} in`;
  return isOneLine ? (
    <Text type="supporting" color="secondary">{[out, all, sum.price].filter(Boolean).join(' · ')}</Text>
  ) : (
    <VStack gap={0} hAlign="end">
      <Text>{out}</Text>
      <Text type="supporting" color="secondary">{all}</Text>
      {sum.price && <Text type="supporting">{sum.price}</Text>}
    </VStack>
  );
};

const tokenColumn = (tasks: Record<string, Sum>): TableColumn<Row> => ({
  key: 'tokens',
  header: 'Tokens',
  align: 'end',
  width: proportional(1, {minWidth: 120}),
  renderCell: t => (tasks[t.id] ? used(tasks[t.id]!) : '–'),
});

/** The columns, with what each task used where the hub counts it. A phone has it under the title. */
function withTokens(columns: TableColumn<Row>[], tasks: Record<string, Sum> | undefined, isPhone: boolean): TableColumn<Row>[] {
  if (!tasks) return columns;
  // The title gives it the room, so the last column stays in view at 1440 px.
  const narrower = columns.map(c => (c.key === 'title' ? {...c, width: proportional(2.5, {minWidth: 300})} : c));
  // What is off the list price is said in the task's details, not in its cell.
  const off = (t: Row) => tasks[t.id]?.off && offWords(tasks[t.id]!.off!);
  const said = (cs: TableColumn<Row>[]) => cs.map(c => (c.key === 'owner' ? {...c, renderCell: (t: Row) => owner(t, off(t))} : c));
  if (!isPhone) return said([...narrower.slice(0, -1), tokenColumn(tasks), ...narrower.slice(-1)]);
  const [first, ...rest] = columns;
  return said([{...first!, renderCell: (t: Row) => (<VStack>{first!.renderCell!(t)}{tasks[t.id] && used(tasks[t.id]!, true)}</VStack>)}, ...rest]);
}

const code = (t: Row) => t.id.replace(/^task:/, '');

/** Every task opens on its own page (#3251), which has the web address of one that has it. */
const titleLink = (t: Row) => (
  <Text display="block" wordBreak="break-word">
    <Link href={taskAddress(t.id)} hasUnderline>{t.title}</Link>
  </Text>
);

/** The board, for the goal of a row's task: a cell is passed no more than its row. */
const Shown = createContext<Board | null>(null);

function Goal({id}: {id: string}) {
  const board = useContext(Shown);
  return board && <ForGoal task={board.state.tasks[id] as KTask} board={board} />;
}

const titleOf = (t: Row) => (
  <VStack gap={0.5}>
    {titleLink(t)}
    {t.wait && <Text type="supporting" display="block" wordBreak="break-word">{waitWords(t.wait)}</Text>}
    <Goal id={t.id} />
  </VStack>
);

const blockersOf = (t: Row) =>
  t.blockers.length ? (
    <Collapsible defaultIsOpen={false} trigger={<Tag label={String(t.blockers.length)} color="yellow" />}>
      <div style={{textAlign: 'start'}}>
        <Text type="supporting" wordBreak="break-word">{t.blockers.join('; ')}</Text>
      </div>
    </Collapsible>
  ) : (
    '0'
  );

/** Details names the one who works, with its program and model (#3258): also an owner the cell already names, where there is something to say of it. */
function Owner({t, more}: {t: Row; more?: string}) {
  const runs = useRunsOn(t.owner);
  return (
    <VStack gap={0.5}>
      {t.head ? <Text display="block"><AgentLink agent={t.head} /></Text> : <Cell isCode>–</Cell>}
      <Members id={t.id} agents={t.owner && (t.owner !== t.head || runs) ? [t.owner] : []} more={more} withRuns />
    </VStack>
  );
}

const owner = (t: Row, more?: string) => <Owner t={t} more={more} />;

const COLUMNS: TableColumn<Row>[] = [
  {key: 'id', header: 'Task', sortable: true, width: proportional(2, {minWidth: 240}), renderCell: t => <Cell isCode>{code(t)}</Cell>},
  {key: 'title', header: 'Title', sortable: true, width: proportional(2.5, {minWidth: 300}), renderCell: titleOf},
  {key: 'state', header: 'State', sortable: true, width: proportional(1, {minWidth: 120}), renderCell: t => <State state={t.state} />},
  {key: 'owner', header: 'Owner', sortable: true, width: proportional(1, {minWidth: 120}), renderCell: t => owner(t)},
  {
    key: 'blockers',
    header: 'Blockers',
    sortable: true,
    align: 'end',
    // A blocker's words are a sentence.
    width: proportional(1.5, {minWidth: 180}),
    renderCell: blockersOf,
  },
  {key: 'since', header: 'For', sortable: true, align: 'end', width: proportional(1, {minWidth: 120}), renderCell: t => age(Date.now() - Date.parse(t.since))},
];

/** A phone has no Title column: the title leads in the first one, with the task's code under it. */
const PHONE_COLUMNS: TableColumn<Row>[] = [
  {
    key: 'id',
    header: 'Task',
    // What leads there is the title, so that is what its header sorts by.
    sortable: {sortKey: 'title'},
    // No wider: the state beside it must be in view too.
    width: proportional(2, {minWidth: 240}),
    renderCell: t => (
      <VStack>
        {titleOf(t)}
        <Cell isCode>{code(t)}</Cell>
      </VStack>
    ),
  },
  ...COLUMNS.filter(c => c.key !== 'id' && c.key !== 'title'),
];

/** Puts a view in the address, in place of the one there: a filter is not a step for Back. */
function show(view: TaskView) {
  const oldURL = location.href;
  history.replaceState(null, '', `${location.pathname}${location.search}#${viewAddress(view)}`);
  dispatchEvent(new HashChangeEvent('hashchange', {oldURL, newURL: location.href}));
}

/**
 * The text filter is one for every tab; here the address holds it too. A new address with one sets
 * the field, and anything else puts the field's into the address.
 */
function useFilterInAddress(card: string | null, filter: string, onFilter: (filter: string) => void) {
  const taken = useRef<string | null | undefined>(undefined);
  useEffect(() => {
    // From the address bar: a draw's `card` can be a keystroke behind what `show` last wrote there.
    const query = () => readAddress(location.hash, null).card;
    // Already gone elsewhere, this tab still drawn: the command menu sets the filter and goes at once.
    if (readAddress(location.hash, null).tab !== 'tasks') return;
    const view = readView(query());
    const isNew = taken.current !== query();
    if (view.q !== filter) {
      if (isNew && view.q) onFilter(view.q);
      else show({...view, q: filter});
    }
    taken.current = query();
  }, [card, filter, onFilter]);
}

const FACET_LABELS: Record<Facet, string> = {state: 'State', owner: 'Owner', project: 'Project'};
const choiceLabel = (facet: Facet, value: string) => (facet === 'state' ? stateWord(value) : facet !== 'owner' ? value : value === NO_OWNER ? 'No owner' : shortId(value));

function Facets({view, choices}: {view: TaskView; choices: Record<Facet, string[]>}) {
  const {isMobile} = useAppShellMobile();
  return FACETS.map(facet => {
    // Two owners of one short name are told apart by their whole ids.
    const names = choices[facet].map(value => choiceLabel(facet, value));
    const options = choices[facet].map((value, i) => ({value, label: names.indexOf(names[i]) === names.lastIndexOf(names[i]) ? names[i] : value}));
    const label = FACET_LABELS[facet];
    return (
      <MultiSelector
        key={facet}
        label={label}
        isLabelHidden
        placeholder={label}
        width={isMobile ? 170 : 180}
        hasClear
        hasSearch={options.length > 15}
        options={options}
        value={view[facet]}
        formatValue={items => `${label}: ${items.length === 1 ? items[0].label : items.length}`}
        onChange={values => show({...view, [facet]: values})}
      />
    );
  });
}

const LANES: Record<string, 'green' | 'red'> = {green: 'green', red: 'red'};

const GATE_COLUMNS: TableColumn<Run>[] = [
  {key: 'gate', header: 'Gate', width: proportional(2, {minWidth: 160}), renderCell: g => <Cell isCode>{`${g.project} ${g.gate}`}</Cell>},
  {
    key: 'verdict',
    header: 'Verdict',
    width: proportional(1, {minWidth: 100}),
    renderCell: g =>
      g.state === 'finished' ? (
        <Tag label={g.verdict ?? ''} color={g.verdict === 'green' ? 'green' : g.isLatest ? 'red' : 'default'} />
      ) : (
        <Tag label="running" color="yellow" />
      ),
  },
  {key: 'sha', header: 'Sha', width: proportional(1, {minWidth: 110}), renderCell: g => <Cell isCode>{(g.sha ?? '').slice(0, 10) || '–'}</Cell>},
  {
    key: 'lanes',
    header: 'Lanes',
    width: proportional(3, {minWidth: 200}),
    renderCell: g => (
      <HStack gap={1} wrap="wrap">
        {Object.entries(g.lanes).map(([name, lane]) => (
          <Tag key={name} label={name} detail={`${lane.result}, ${lane.secs}s`} color={lane.result === 'red' && !g.isLatest ? 'default' : (LANES[lane.result] ?? 'default')} />
        ))}
      </HStack>
    ),
  },
  {key: 'since', header: 'Age', align: 'end', width: proportional(1, {minWidth: 70}), renderCell: g => age(Date.now() - Date.parse(g.since))},
];

/** The list, or the one task the address names. */
export function Tasks(props: TabProps) {
  const {task} = readView(props.card);
  return task ? <TaskPage key={task} id={task} board={props.board} token={props.token} skew={props.skew} /> : <TaskList {...props} />;
}

function TaskList({title, board, filter, onFilter, all, card}: TabProps) {
  const {isMobile} = useAppShellMobile();
  const view = useMemo(() => readView(card), [card]);
  useFilterInAddress(card, filter, onFilter);
  // The same rows across the draws of a growing table, so only the new ones are built.
  // Ended ones are behind a press, and shown where the address or the filters ask for them.
  const [isPressed, setPressed] = useState(() => opened.get('tasks:ended') ?? false);
  const isAskedFor = all.isAsked || view.state.some(state => TERMINAL.includes(state));
  const hasEnded = isPressed || isAskedFor;
  // The choices of the filters come from the tasks sent: a filter that is reached for wants them all.
  const [isFiltering, setFiltering] = useState(false);
  const older = useOlder(hasEnded || isFiltering);
  const isWaiting = hasEnded && !older.isHere;
  const {rows, matched, unfiltered} = useMemo(() => taskRows(board, filter, all.isShown, Date.now(), view, hasEnded), [board, filter, all.isShown, view, hasEnded]);
  // The column is there only when a task shown has a number to put in it.
  const sums = rows.some(r => board.tokens?.tasks[r.id]) ? board.tokens?.tasks : undefined;
  const columns = useMemo(() => withTokens(isMobile ? PHONE_COLUMNS : COLUMNS, sums, isMobile), [isMobile, sums]);
  const choices = useMemo(() => taskChoices(board, view), [board, view]);
  const sortable = useTableSortable<Row, SortKey>({
    sort: view.sort ? [{sortKey: view.sort.key, direction: view.sort.isDescending ? 'descending' : 'ascending'}] : [],
    onSortChange: ([next]) => show({...view, sort: next ? {key: next.sortKey, isDescending: next.direction === 'descending'} : null}),
    // A second press turns the order round; Clear goes back to the tab's own.
    allowUnsortedState: false,
  });
  const isFiltered = !!filter.trim() || FACETS.some(facet => view[facet].length);
  const clear = () => {
    onFilter('');
    show(NO_VIEW);
  };
  const count = useGrowing(rows.length);
  const drawn = useMemo(() => rows.slice(0, count) as Row[], [rows, count]);
  const why = partialWords(drawn.map(r => sums?.[r.id]));
  const gates = gateRows(board, filter) as Run[];
  const total = board.task_window?.total ?? Object.keys(board.state.tasks).length;
  const open = Object.values(board.state.tasks).filter(t => !TERMINAL.includes(taskState(t) ?? '')).length;
  const isEndedHidden = !hasEnded && total > open;
  const hasMore = hasEnded && (all.isAsked || matched > rows.length || total > (board.task_window?.shipped ?? total));
  return (
    <Page title={title} summary={`${open} open.`} filter={filter} onFilter={onFilter}>
      {gates.length > 0 && (
        <VStack gap={2}>
          <Heading level={2}>Release gates</Heading>
          <Table density="compact" idKey="id" data={gates} columns={GATE_COLUMNS} verticalAlign="top" />
        </VStack>
      )}
      {total > 0 && (
        <HStack gap={2} vAlign="center" wrap="wrap">
          <div style={{display: 'contents'}} onPointerDownCapture={() => setFiltering(true)} onFocusCapture={() => setFiltering(true)}>
            <Facets view={view} choices={choices} />
          </div>
          {isFiltered && (
            <Text type="supporting" color="secondary" hasTabularNumbers role="status">
              {`${rows.length} of ${unfiltered} shown`}
            </Text>
          )}
          {!isAskedFor && total > open && (
            <Button
              size="sm"
              variant="secondary"
              aria-pressed={isPressed}
              label={isPressed ? 'Hide ended' : 'Show ended'}
              onClick={() => {
                opened.set('tasks:ended', !isPressed);
                setPressed(!isPressed);
              }}
            />
          )}
          {(isFiltered || view.sort) && <Button size="sm" variant="ghost" label="Clear" tooltip="Clear the filters and the order" onClick={clear} />}
        </HStack>
      )}
      {!older.isHere && (hasEnded || (isFiltering && older.error)) && <OlderWait older={older} />}
      {rows.length > 0 ? (
        <VStack gap={2} paddingBlockStart={gates.length > 0 ? 4 : 0}>
          {gates.length > 0 && <Heading level={2}>Tasks</Heading>}
          <Shown value={board}>
            <Table density="compact" hasHover idKey="id" plugins={{sortable}} data={drawn} columns={columns} verticalAlign="top" />
          </Shown>
          {why && <Text type="supporting" color="secondary">{why}</Text>}
          {sums && board.tokens?.priced && <Text type="supporting" color="secondary">{priceNote(board.tokens.priced)}</Text>}
        </VStack>
      ) : isWaiting ? null : total === 0 ? (
        <EmptyState headingLevel={2} title="No tasks yet" actions={<Button label="Start with a goal" variant="secondary" href="#goals" />} />
      ) : (
        <EmptyState
          headingLevel={2}
          title={isFiltered ? (isEndedHidden ? 'No open task matches' : 'Nothing open or recent matches') : 'No open task'}
          description={isEndedHidden ? 'Ended ones are behind Show ended.' : 'Older tasks sit behind the show-all button below.'}
        />
      )}
      {hasMore && !isWaiting && (
        <HStack gap={2} vAlign="center" wrap="wrap">
          <Text type="supporting" color="secondary">
            {all.isShown ? `Showing all ${total} tasks.` : 'Open, plus ended in the last 7 days.'}
          </Text>
          <Button size="sm" variant="ghost" isLoading={all.isAsked && !all.isShown} label={all.isAsked ? 'show the last 7 days' : `show all ${total}`} onClick={all.toggle} />
        </HStack>
      )}
    </Page>
  );
}
