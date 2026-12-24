import {useMemo} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {pixel, proportional, Table, type TableColumn} from '@astryxdesign/core/Table';
import {Heading, Text} from '@astryxdesign/core/Text';
import {age} from '../board.ts';
import {Cell, State, Tag} from '../Cells.tsx';
import {shortId} from '../findings.ts';
import {Page} from '../Page.tsx';
import {agentRows, megabytes, outsideRows, type AgentRow, type OutsideRow} from '../tables.ts';
import {useGrowing} from '../useGrowing.ts';
import {TaskList} from './marks.tsx';
import type {TabProps} from './tab.ts';

type Row = AgentRow & Record<string, unknown>;

const tasks = (a: Row) => <TaskList tasks={a.tasks} />;

// Numbers and the state have fixed widths; the names share the rest by weight. The table is at least
// the fixed widths plus max(minWidth / weight) x the sum of weights: 1440 px beside the menu holds it.
const COLUMNS: TableColumn<Row>[] = [
  {key: 'id', header: 'Agent', width: proportional(1.5, {minWidth: 120}), renderCell: a => <Cell isCode>{shortId(a.id)}</Cell>},
  {
    key: 'state',
    header: 'State',
    width: pixel(128),
    renderCell: a => (
      <HStack gap={1} wrap="wrap" vAlign="center">
        <State state={a.state} />
        {a.stuck && <Tag label={a.stuck.cause} detail={a.stuck.detail} color="yellow" />}
      </HStack>
    ),
  },
  {key: 'since', header: 'For', align: 'end', width: pixel(68), renderCell: a => age(Date.now() - Date.parse(a.since))},
  {key: 'cpu', header: 'CPU', align: 'end', width: pixel(56), renderCell: a => (a.usage?.cpu_pct != null ? `${a.usage.cpu_pct}%` : '–')},
  {key: 'memory', header: 'Memory', align: 'end', width: pixel(84), renderCell: a => (a.usage?.rss_kb != null ? megabytes(a.usage.rss_kb) : '–')},
  {key: 'task', header: 'Task', width: proportional(1.5, {minWidth: 120}), renderCell: tasks},
  {key: 'role', header: 'Role', width: proportional(1.3, {minWidth: 104}), renderCell: a => <Cell>{a.role}</Cell>},
  {key: 'lead', header: 'Lead', width: proportional(1.3, {minWidth: 104}), renderCell: a => <Cell>{shortId(a.lead)}</Cell>},
  {key: 'branch', header: 'Branch', width: proportional(1, {minWidth: 80}), renderCell: a => <Cell isCode>{a.branch}</Cell>},
  {key: 'host', header: 'Host', width: pixel(96), renderCell: a => <Cell>{a.host}</Cell>},
  {
    key: 'findings',
    header: 'Findings',
    // The longest kind with its count, `review-capacity ×2`, on one line: a tag never wraps, it is cut.
    width: pixel(152),
    renderCell: a => (
      <HStack gap={1} wrap="wrap">
        {a.findings.map(f => (
          <Tag key={f.kind} label={f.label} detail={f.details.join('\n')} color={f.needsYou ? 'red' : 'default'} />
        ))}
      </HStack>
    ),
  },
];
/** A phone shows the task under the agent, in view without scrolling; it has no room for branch and host. */
const PHONE_COLUMNS: TableColumn<Row>[] = [
  {
    key: 'id',
    header: 'Agent',
    width: proportional(2, {minWidth: 190}),
    renderCell: a => (
      <VStack gap={1}>
        <Cell isCode>{shortId(a.id)}</Cell>
        {tasks(a)}
      </VStack>
    ),
  },
  // A phone's system font can be wider than the page's own: the longest tag gets more room.
  ...COLUMNS.filter(c => !['id', 'task', 'branch', 'host'].includes(c.key)).map(c => (c.key === 'findings' ? {...c, width: pixel(184)} : c)),
];

type Outside = OutsideRow & Record<string, unknown>;

const OUTSIDE_COLUMNS: TableColumn<Outside>[] = [
  {key: 'program', header: 'Program', width: pixel(96), renderCell: u => <Cell>{u.program}</Cell>},
  {key: 'folder', header: 'Folder', width: proportional(1, {minWidth: 120}), renderCell: u => <Cell isCode>{u.folder}</Cell>},
  {key: 'host', header: 'Host', width: pixel(96), renderCell: u => <Cell>{u.host}</Cell>},
  {key: 'since', header: 'For', align: 'end', width: pixel(88), renderCell: u => age(Date.now() - Date.parse(u.since))},
];

export function Agents({title, board, filter, onFilter}: TabProps) {
  const {isMobile} = useAppShellMobile();
  const rows = useMemo(() => agentRows(board, filter) as Row[], [board, filter]);
  const shown = useGrowing(rows.length, 8);
  const drawn = useMemo(() => rows.slice(0, shown), [rows, shown]);
  const agents = Object.values(board.state.agents) as {state?: string}[];
  const count = (...states: string[]) => agents.filter(a => states.includes(a.state ?? '')).length;
  const summary = `${agents.length} up: ${count('working')} working, ${count('idle', 'done')} idle, ${count('blocked')} blocked.`;
  const outside = outsideRows(board, filter) as Outside[];
  return (
    <Page title={title} summary={summary} filter={filter} onFilter={onFilter}>
      {!agents.length ? (
        <EmptyState headingLevel={2} title="No agents up" description="Agents appear here as soon as a host agent sees them in herdr." />
      ) : !rows.length ? (
        !outside.length && <EmptyState headingLevel={2} title="Nothing matches the filter" description="Clear the filter to see everything." />
      ) : (
        <Table density="compact" hasHover idKey="id" data={drawn} columns={isMobile ? PHONE_COLUMNS : COLUMNS} verticalAlign="top" />
      )}
      {!!outside.length && (
        <VStack gap={2}>
          <Heading level={2}>Running outside the fleet</Heading>
          <Text color="secondary">The fleet sees these, but cannot message, steer or retire them; new work started with agent-fleet spawn is managed.</Text>
          <Table density="compact" idKey="id" data={outside} columns={OUTSIDE_COLUMNS} verticalAlign="top" />
        </VStack>
      )}
    </Page>
  );
}
