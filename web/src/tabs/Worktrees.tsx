import {useState} from 'react';
import {Badge} from '@astryxdesign/core/Badge';
import {Collapsible} from '@astryxdesign/core/Collapsible';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Heading, Text} from '@astryxdesign/core/Text';
import {Tooltip} from '@astryxdesign/core/Tooltip';
import {ago, mb, plural, type Fleet} from '../fleet.ts';
import {opened} from '../opened.ts';
import {Page} from '../Page.tsx';
import type {Kept} from '../kept.ts';
import {useAsked} from '../useAsked.ts';
import {KeptList} from './Kept.tsx';
import {worktreeRows, type Group, type Row} from '../worktrees.ts';
import {Flags, Hint, Members, Path, TaskList} from './marks.tsx';
import {Dim, Plain, Sheet, Words, type Column} from './Sheet.tsx';
import type {TabProps} from './tab.ts';

const Count = ({value}: {value?: number}) =>
  value ? <Badge variant="warning" label={value} /> : <Dim>0</Dim>;

const COLUMNS: Column<Row>[] = [
  {key: 'branch', header: 'Branch', width: 200, phoneWidth: 160, cell: row => (
    <VStack gap={1}>
      {row.worktree ? <Words>{row.branch}</Words> : <Hint color="orange" label={row.branch} />}
      <TaskList tasks={row.tasks} />
    </VStack>
  )},
  {key: 'agents', header: 'Agent', width: 130, cell: row => (
    <VStack gap={0.5}>
      <Words>{row.agents.join(', ')}</Words>
      <Members id={row.key} names={row.members} />
    </VStack>
  )},
  {key: 'unpushed', header: 'Unpushed', width: 90, phoneWidth: 108, end: true, isFirstOnPhone: true, cell: row => row.worktree && <Count value={row.worktree.unpushed} />},
  {key: 'dirty', header: 'Dirty', width: 70, end: true, isFirstOnPhone: true, cell: row => row.worktree && <Count value={row.worktree.dirty} />},
  {key: 'runs', header: 'Runs', width: 90, end: true, cell: row => {
    if (!row.procs) return <Dim>–</Dim>;
    return (
      <Tooltip content={row.procs.names.join(', ')}>
        <Plain>{`${row.procs.procs} · ${mb(row.procs.rss_kb)}`}</Plain>
      </Tooltip>
    );
  }},
  {key: 'commit', header: 'Last commit', width: 100, phoneWidth: 130, end: true, cell: row => <Plain>{ago(row.worktree?.last_commit)}</Plain>},
  {key: 'findings', header: 'Findings', width: 120, cell: row => <HStack gap={1} wrap="wrap"><Flags flags={row.flags} /></HStack>},
  {key: 'host', header: 'Host', width: 80, isWideOnly: true, cell: row => <Dim>{row.host}</Dim>},
  {key: 'path', header: 'Path', width: 240, isWideOnly: true, cell: row => <Path path={row.path} />},
];

const Rows = ({rows}: {rows: Row[]}) => <Sheet rows={rows} columns={COLUMNS} filter="" />;

/** A repository's quiet ones, folded. Their table is built only while it is open. */
function Quiet({repo, rows}: {repo: string; rows: Row[]}) {
  const key = `worktrees:quiet:${repo}`;
  const [isOpen, setOpen] = useState(() => opened.get(key) ?? false);
  const toggle = (next: boolean) => {
    opened.set(key, next);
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

function Repo({repo, shown, quiet}: Group) {
  return (
    <VStack gap={2}>
      <HStack gap={2} vAlign="center">
        <Heading level={2} wordBreak="break-word">{repo || 'Deleted worktrees'}</Heading>
        {/* A long repository name wraps; it does not squeeze its count. */}
        <StackItem style={{flexShrink: 0}}>
          <Badge variant="neutral" label={shown.length + quiet.length} />
        </StackItem>
      </HStack>
      {shown.length > 0 && <Rows rows={shown} />}
      {quiet.length > 0 && <Quiet repo={repo} rows={quiet} />}
    </VStack>
  );
}

export function WorktreesTab({title, board, filter, onFilter, token}: TabProps) {
  const kept = useAsked<Kept[]>('/kept', token, 60_000);
  const groups = worktreeRows(board as Fleet, filter);
  return (
    <Page title={title} summary="Every git worktree the hosts report: unsaved work, what runs in it, what needs a look." filter={filter} onFilter={onFilter}>
      <VStack gap={6}>
        {kept && <KeptList kept={kept} fleet={board as Fleet} filter={filter} />}
        {groups.length ? (
          groups.map(group => <Repo key={group.repo} {...group} />)
        ) : filter.trim() ? (
          <EmptyState headingLevel={2} title="Nothing matches the filter" description="Clear the filter to see everything." />
        ) : (
          <EmptyState headingLevel={2} title="No worktrees reported yet" description="Host agents report every git worktree of the repositories their agents work in." />
        )}
      </VStack>
    </Page>
  );
}
