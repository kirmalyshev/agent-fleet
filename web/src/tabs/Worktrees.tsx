import {useState} from 'react';
import {Badge} from '@astryxdesign/core/Badge';
import {Card} from '@astryxdesign/core/Card';
import {Collapsible} from '@astryxdesign/core/Collapsible';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {useMediaQuery} from '@astryxdesign/core/hooks';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {proportional, Table, type TableColumn} from '@astryxdesign/core/Table';
import {Text} from '@astryxdesign/core/Text';
import {Tooltip} from '@astryxdesign/core/Tooltip';
import {ago, mb, plural, type Fleet} from '../fleet.ts';
import {opened} from '../opened.ts';
import {Page} from '../Page.tsx';
import {worktreeRows, type Row} from '../worktrees.ts';
import {Flags, Hint, Path} from './marks.tsx';
import type {TabProps} from './tab.ts';

type Cells = Row & Record<string, unknown>;

const Count = ({value}: {value?: number}) =>
  value ? <Badge variant="warning" label={value} /> : <Text type="supporting" color="secondary">0</Text>;
const Words = ({children}: {children: string}) => <Text type="code" wordBreak="break-all">{children}</Text>;

const column = (key: string, header: string, minWidth: number, renderCell: (row: Cells) => React.ReactNode, align?: 'end'): TableColumn<Cells> => ({
  key, header, renderCell, align, width: proportional(minWidth / 100, {minWidth}),
});

const COLUMNS = [
  column('branch', 'Branch', 160, row => (row.worktree ? <Words>{row.branch}</Words> : <Hint color="orange" label={row.branch} />)),
  column('agents', 'Agent', 130, row => <Words>{row.agents.join(', ')}</Words>),
  column('unpushed', 'Unpushed', 90, row => row.worktree && <Count value={row.worktree.unpushed} />, 'end'),
  column('dirty', 'Dirty', 70, row => row.worktree && <Count value={row.worktree.dirty} />, 'end'),
  column('runs', 'Runs', 90, row => {
    if (!row.procs) return <Text type="supporting" color="secondary">–</Text>;
    return (
      <Tooltip content={row.procs.names.join(', ')}>
        <Text type="supporting" hasTabularNumbers>{`${row.procs.procs} · ${mb(row.procs.rss_kb)}`}</Text>
      </Tooltip>
    );
  }, 'end'),
  column('commit', 'Last commit', 100, row => <Text type="supporting" hasTabularNumbers>{ago(row.worktree?.last_commit)}</Text>, 'end'),
  column('findings', 'Findings', 120, row => <HStack gap={1} wrap="wrap"><Flags flags={row.flags} /></HStack>),
  column('host', 'Host', 80, row => <Text type="supporting" color="secondary" wordBreak="break-all">{row.host}</Text>),
  column('path', 'Path', 240, row => <Path path={row.path} />),
];
/** A phone has no room for these two. */
const WIDE_ONLY = ['host', 'path'];
/** A phone shows these first, beside the branch: the unsaved work is what the tab is for. */
const UNSAVED = ['unpushed', 'dirty'];
const [BRANCH, ...REST] = COLUMNS.filter(c => !WIDE_ONLY.includes(c.key));
const NARROW = [BRANCH, ...REST.filter(c => UNSAVED.includes(c.key)), ...REST.filter(c => !UNSAVED.includes(c.key))];

function Rows({rows}: {rows: Row[]}) {
  const isNarrow = useMediaQuery('(max-width: 640px)');
  const columns = isNarrow ? NARROW : COLUMNS;
  return (
    <Card padding={2}>
      <Table<Cells> density="compact" data={rows as Cells[]} idKey="key" columns={columns} />
    </Card>
  );
}

/** The quiet ones, folded. Their table is built only while it is open. */
function Quiet({rows}: {rows: Row[]}) {
  const [isOpen, setOpen] = useState(() => opened.get('worktrees:quiet') ?? false);
  const toggle = (next: boolean) => {
    opened.set('worktrees:quiet', next);
    setOpen(next);
  };
  return (
    <Collapsible
      isOpen={isOpen}
      onOpenChange={toggle}
      trigger={
        <Text wordBreak="break-word">
          <Text weight="semibold">{plural(rows.length, 'quiet worktree')}</Text>
          <Text type="supporting" color="secondary">{'  merged, clean, no agent, nothing running'}</Text>
        </Text>
      }>
      {isOpen && <Rows rows={rows} />}
    </Collapsible>
  );
}

export function WorktreesTab({title, board, filter, onFilter}: TabProps) {
  const fleet = board as Fleet;
  const {shown, quiet} = worktreeRows(fleet, filter);
  const isFiltered = !!filter.trim();
  return (
    <Page title={title} summary="Every git worktree the hosts report: unsaved work, what runs in it, what needs a look." filter={filter} onFilter={onFilter}>
      <VStack gap={4}>
        {shown.length ? (
          <Rows rows={shown} />
        ) : quiet.length ? (
          <EmptyState headingLevel={2} title={isFiltered ? 'Every match is a quiet worktree' : 'Every worktree is quiet'} description="Merged, clean, agentless, nothing running: they sit folded below." />
        ) : isFiltered ? (
          <EmptyState headingLevel={2} title="Nothing matches the filter" description="Clear the filter to see everything." />
        ) : (
          <EmptyState headingLevel={2} title="No worktrees reported yet" description="Host agents report every git worktree of the repositories their agents work in." />
        )}
        {quiet.length > 0 && <Quiet rows={quiet} />}
      </VStack>
    </Page>
  );
}
