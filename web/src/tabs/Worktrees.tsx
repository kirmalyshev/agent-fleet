import {useState} from 'react';
import {Badge} from '@astryxdesign/core/Badge';
import {Collapsible} from '@astryxdesign/core/Collapsible';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import {Tooltip} from '@astryxdesign/core/Tooltip';
import {ago, mb, plural, type Fleet} from '../fleet.ts';
import {opened} from '../opened.ts';
import {Page} from '../Page.tsx';
import {worktreeRows, type Row} from '../worktrees.ts';
import {Flags, Hint, Path} from './marks.tsx';
import {Dim, Plain, Sheet, Words, type Column} from './Sheet.tsx';
import type {TabProps} from './tab.ts';

const Count = ({value}: {value?: number}) =>
  value ? <Badge variant="warning" label={value} /> : <Dim>0</Dim>;

const COLUMNS: Column<Row>[] = [
  {key: 'branch', header: 'Branch', width: 160, cell: row => (row.worktree ? <Words>{row.branch}</Words> : <Hint color="orange" label={row.branch} />)},
  {key: 'agents', header: 'Agent', width: 130, cell: row => <Words>{row.agents.join(', ')}</Words>},
  {key: 'unpushed', header: 'Unpushed', width: 90, end: true, isFirstOnPhone: true, cell: row => row.worktree && <Count value={row.worktree.unpushed} />},
  {key: 'dirty', header: 'Dirty', width: 70, end: true, isFirstOnPhone: true, cell: row => row.worktree && <Count value={row.worktree.dirty} />},
  {key: 'runs', header: 'Runs', width: 90, end: true, cell: row => {
    if (!row.procs) return <Dim>–</Dim>;
    return (
      <Tooltip content={row.procs.names.join(', ')}>
        <Plain>{`${row.procs.procs} · ${mb(row.procs.rss_kb)}`}</Plain>
      </Tooltip>
    );
  }},
  {key: 'commit', header: 'Last commit', width: 100, end: true, cell: row => <Plain>{ago(row.worktree?.last_commit)}</Plain>},
  {key: 'findings', header: 'Findings', width: 120, cell: row => <HStack gap={1} wrap="wrap"><Flags flags={row.flags} /></HStack>},
  {key: 'host', header: 'Host', width: 80, isWideOnly: true, cell: row => <Dim>{row.host}</Dim>},
  {key: 'path', header: 'Path', width: 240, isWideOnly: true, cell: row => <Path path={row.path} />},
];

const Rows = ({rows}: {rows: Row[]}) => <Sheet rows={rows} columns={COLUMNS} filter="" />;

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
