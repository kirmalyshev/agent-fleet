import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {pixel, proportional, Table, type TableColumn} from '@astryxdesign/core/Table';
import {age} from '../board.ts';
import {Cell, State, Tag} from '../Cells.tsx';
import {shortId} from '../findings.ts';
import {Page} from '../Page.tsx';
import {agentRows, megabytes, type AgentRow} from '../tables.ts';
import {Task} from './marks.tsx';
import type {TabProps} from './tab.ts';

type Row = AgentRow & Record<string, unknown>;

const tasks = (a: Row) => (
  <VStack gap={1}>
    {a.tasks.map(t => (
      <Task key={t.name} task={t} />
    ))}
  </VStack>
);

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
  ...COLUMNS.filter(c => !['id', 'task', 'branch', 'host'].includes(c.key)),
];

export function Agents({title, board, filter, onFilter}: TabProps) {
  const {isMobile} = useAppShellMobile();
  const rows = agentRows(board, filter) as Row[];
  const agents = Object.values(board.state.agents) as {state?: string}[];
  const count = (...states: string[]) => agents.filter(a => states.includes(a.state ?? '')).length;
  const summary = `${agents.length} up: ${count('working')} working, ${count('idle', 'done')} idle, ${count('blocked')} blocked.`;
  return (
    <Page title={title} summary={summary} filter={filter} onFilter={onFilter}>
      {!agents.length ? (
        <EmptyState headingLevel={2} title="No agents up" description="Agents appear here as soon as a host agent sees them in herdr." />
      ) : !rows.length ? (
        <EmptyState headingLevel={2} title="Nothing matches the filter" description="Clear the filter to see everything." />
      ) : (
        <Table density="compact" hasHover idKey="id" data={rows} columns={isMobile ? PHONE_COLUMNS : COLUMNS} verticalAlign="top" />
      )}
    </Page>
  );
}
