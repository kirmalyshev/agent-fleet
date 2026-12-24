import {useMemo} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {proportional, Table, type TableColumn} from '@astryxdesign/core/Table';
import {Heading, Text} from '@astryxdesign/core/Text';
import {age, taskState, TERMINAL} from '../board.ts';
import {Cell, State, Tag} from '../Cells.tsx';
import {ExtLink} from '../ExtLink.tsx';
import {shortId} from '../findings.ts';
import {webUrl} from '../inbox.ts';
import {Page} from '../Page.tsx';
import {gateRows, taskRows, type GateRow, type TaskRow} from '../tables.ts';
import {useGrowing} from '../useGrowing.ts';
import type {TabProps} from './tab.ts';

type Row = TaskRow & Record<string, unknown>;
type Run = GateRow & Record<string, unknown>;

const code = (t: Row) => t.id.replace(/^task:/, '');

// An address from data is a link only when it is a web address.
const titleOf = (t: Row) =>
  webUrl(t.url) ? (
    <Text display="block" wordBreak="break-word">
      <ExtLink href={t.url!}>
        {t.title}
      </ExtLink>
    </Text>
  ) : (
    <Cell>{t.title}</Cell>
  );

const COLUMNS: TableColumn<Row>[] = [
  {key: 'id', header: 'Task', width: proportional(2, {minWidth: 240}), renderCell: t => <Cell isCode>{code(t)}</Cell>},
  {key: 'state', header: 'State', width: proportional(1, {minWidth: 120}), renderCell: t => <State state={t.state} />},
  {key: 'owner', header: 'Owner', width: proportional(1, {minWidth: 120}), renderCell: t => <Cell isCode>{shortId(t.owner) || '–'}</Cell>},
  {
    key: 'blockers',
    header: 'Blockers',
    align: 'end',
    width: proportional(1, {minWidth: 120}),
    renderCell: t => (t.blockers.length ? <Tag label={String(t.blockers.length)} detail={t.blockers.join('\n')} color="yellow" /> : '0'),
  },
  {key: 'since', header: 'For', align: 'end', width: proportional(1, {minWidth: 120}), renderCell: t => age(Date.now() - Date.parse(t.since))},
  {key: 'title', header: 'Title', width: proportional(3, {minWidth: 360}), renderCell: titleOf},
];

/** A phone shows the first columns only: the title leads there, with the task's code under it. */
const PHONE_COLUMNS: TableColumn<Row>[] = [
  {
    key: 'id',
    header: 'Task',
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

export function Tasks({title, board, filter, onFilter, all}: TabProps) {
  const {isMobile} = useAppShellMobile();
  // The same rows across the draws of a growing table, so only the new ones are built.
  const {rows, matched} = useMemo(() => taskRows(board, filter, all.isShown, Date.now()), [board, filter, all.isShown]);
  const count = useGrowing(rows.length);
  const drawn = useMemo(() => rows.slice(0, count) as Row[], [rows, count]);
  const gates = gateRows(board, filter) as Run[];
  const total = board.task_window?.total ?? Object.keys(board.state.tasks).length;
  const open = Object.values(board.state.tasks).filter(t => !TERMINAL.includes(taskState(t) ?? '')).length;
  const hasMore = all.isAsked || matched > rows.length || total > (board.task_window?.shipped ?? total);
  return (
    <Page title={title} summary={`${open} open, ${total} in all.`} filter={filter} onFilter={onFilter}>
      {gates.length > 0 && (
        <VStack gap={2}>
          <Heading level={2}>Release gates</Heading>
          <Table density="compact" idKey="id" data={gates} columns={GATE_COLUMNS} verticalAlign="top" />
        </VStack>
      )}
      {rows.length > 0 ? (
        <VStack gap={2} paddingBlockStart={gates.length > 0 ? 4 : 0}>
          {gates.length > 0 && <Heading level={2}>Tasks</Heading>}
          <Table density="compact" hasHover idKey="id" data={drawn} columns={isMobile ? PHONE_COLUMNS : COLUMNS} verticalAlign="top" />
        </VStack>
      ) : total === 0 ? (
        <EmptyState headingLevel={2} title="No tasks yet" description="Agents record theirs with agent-fleet task add when they start an issue." />
      ) : (
        <EmptyState
          headingLevel={2}
          title={filter.trim() ? 'Nothing open or recent matches' : 'Nothing open or ended in the last 7 days'}
          description="Older tasks sit behind the show-all button below."
        />
      )}
      {hasMore && (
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
