import {useLayoutEffect, useRef, type ReactNode} from 'react';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import {TreeList, type TreeListItemData} from '@astryxdesign/core/TreeList';
import {ago, mb, plural, type Fleet} from '../fleet.ts';
import {webUrl} from '../inbox.ts';
import {Name} from '../Name.tsx';
import {opened} from '../opened.ts';
import {SetupCleanup} from '../SetupCleanup.tsx';
import {Page} from '../Page.tsx';
import {treeRows, type AgentRow, type RepoRow, type TaskRow, type TeamNode, type WorktreeRow} from '../tree.ts';
import {useGrowing} from '../useGrowing.ts';
import {AgentState} from '../StateMark.tsx';
import {Flags, Hint, Path, State} from './marks.tsx';
import type {TabProps} from './tab.ts';

/** A row: its marks on one line that wraps, its facts under it. `id` names it for `opened`. */
function Row({id, children, facts}: {id: string; children: ReactNode; facts?: ReactNode}) {
  return (
    <VStack gap={0.5} data-node={id}>
      <HStack gap={2} vAlign="center" wrap="wrap">{children}</HStack>
      {facts && <Text type="supporting" color="secondary" wordBreak="break-word">{facts}</Text>}
    </VStack>
  );
}

/** `node` is one branch of the tree; `open` says how it starts until a person says otherwise. */
type Make = (id: string, open: boolean, label: ReactNode, children: () => TreeListItemData[]) => TreeListItemData;

function taskItem(under: string, task: TaskRow): TreeListItemData {
  const url = task.url && webUrl(task.url) ? task.url : undefined;
  return {
    id: `${under} ${task.id}`,
    href: url,
    target: url ? '_blank' : undefined,
    label: (
      <Row id={`${under} ${task.id}`} facts={task.title}>
        <State state={task.state} />
        <Name color="primary">{task.name}</Name>
        {task.blockers.map((b, i) => (
          <Hint key={i} color="orange" label="blocked" detail={b.what + (b.unblocks_when ? ` · until ${b.unblocks_when}` : '')} />
        ))}
        <Text type="supporting" color="secondary" hasTabularNumbers>{ago(task.since)}</Text>
      </Row>
    ),
  };
}

function agentItem(make: Make, under: string, agent: AgentRow): TreeListItemData {
  const id = `${under} ${agent.id}`;
  const cpu = agent.usage?.cpu_pct;
  const facts = [agent.host, `for ${ago(agent.since)}`, cpu != null ? `${cpu}% · ${mb(agent.usage?.rss_kb ?? 0)}` : ''].filter(Boolean).join(' · ');
  const label = (
    <Row id={id} facts={facts}>
      <AgentState state={agent.state} />
      <Name color="primary">{agent.name}</Name>
      {agent.stuck?.cause && <Hint color="orange" label={agent.stuck.cause} detail={agent.stuck.detail} />}
      <Flags flags={agent.flags} />
    </Row>
  );
  return agent.tasks.length ? make(id, true, label, () => agent.tasks.map(task => taskItem(id, task))) : {id, label};
}

function worktreeItem(make: Make, row: WorktreeRow): TreeListItemData {
  const {worktree, procs} = row;
  const id = `w:${row.key}`;
  const label = (
    <VStack gap={0.5} data-node={id}>
      <HStack gap={2} vAlign="center" wrap="wrap">
        <Name color="primary">{row.branch}</Name>
        {row.isMain && <Hint label="main" />}
        {worktree.in_main && <Hint label="in main" detail="Everything this branch changed is already in the default branch." />}
        {!!worktree.unpushed && <Hint color="orange" label={`${worktree.unpushed} unpushed`} />}
        {!!worktree.dirty && <Hint color="orange" label={`${worktree.dirty} dirty`} />}
        {procs && <Hint label={`runs ${procs.procs} · ${mb(procs.rss_kb)}`} detail={procs.names.join(', ')} />}
        <Flags flags={row.flags} />
        <Text type="supporting" color="secondary" hasTabularNumbers>{ago(worktree.last_commit)}</Text>
      </HStack>
      <Path path={worktree.path ?? ''} />
    </VStack>
  );
  return make(id, row.isOpen, label, () =>
    row.agents.length
      ? row.agents.map(agent => agentItem(make, id, agent))
      : [{id: `${id} none`, label: <Text type="supporting" color="secondary">No agent works here.</Text>}],
  );
}

/** `under` is the node the team stands in: two repositories can have a team of one lead. */
function teamItem<T>(make: Make, under: string, team: TeamNode<T>, unsaved: number, items: () => TreeListItemData[]): TreeListItemData {
  const id = `t:${under} ${team.head}`;
  return make(id, team.isFound,
    <Row id={id} facts={team.words}>
      <Name color="primary">{`${team.name}’s team`}</Name>
      {!!unsaved && <Hint color="orange" label={`${unsaved} unsaved`} />}
      {!!team.findings && <Hint label={plural(team.findings, 'finding')} />}
      {team.wrong && <Hint color="orange" label={team.wrong} />}
    </Row>,
    items);
}

function repoItem(make: Make, repo: RepoRow, given: Fleet['given']): TreeListItemData {
  const id = `r:${repo.key}`;
  const quiet = `q:${repo.key}`;
  const label = (
    <HStack gap={2} vAlign="center" wrap="wrap" width="100%">
    <Row id={id} facts={`${repo.host} · ${plural(repo.worktrees, 'worktree')} · ${plural(repo.agents, 'agent')}`}>
      <Text weight="semibold" wordBreak="break-word">{repo.name}</Text>
      {!!repo.working && <Hint color="green" label={`${repo.working} working`} />}
      {!!repo.unsaved && <Hint color="orange" label={`${repo.unsaved} unsaved`} />}
      {!!repo.findings && <Hint label={plural(repo.findings, 'finding')} />}
    </Row>
    <SetupCleanup host={repo.host} path={repo.path} given={given} />
    </HStack>
  );
  return make(id, true, label, () => [
    ...repo.active.map(row => worktreeItem(make, row)),
    ...repo.teams.map(team =>
      teamItem(make, repo.key, team, team.rows.filter(row => row.worktree.unpushed || row.worktree.dirty).length, () => team.rows.map(row => worktreeItem(make, row)))),
    ...(repo.quiet.length
      ? [make(quiet, false,
          <Row id={quiet} facts="no agent, nothing unsaved, no findings">
            <Text color="secondary">{plural(repo.quiet.length, 'quiet worktree')}</Text>
          </Row>,
          () => repo.quiet.map(row => worktreeItem(make, row)))]
      : []),
  ]);
}

/** The rows on the page: each item, and what is under an open one. */
const rowCount = (items: TreeListItemData[]): number =>
  items.reduce((n, item) => n + 1 + (item.isExpanded ? rowCount(item.children ?? []) : 0), 0);

/** The first `count` rows. An open branch keeps one at least: it stays a branch while the rest comes. */
function firstRows(items: TreeListItemData[], count: number): TreeListItemData[] {
  let left = count;
  const take = (list: TreeListItemData[]) => {
    const out: TreeListItemData[] = [];
    for (const item of list) {
      if (left <= 0 && out.length) break;
      left -= 1;
      out.push(item.isExpanded && item.children ? {...item, children: take(item.children)} : item);
    }
    return out;
  };
  return take(items);
}

/**
 * The library's tree keeps what is open to itself and forgets it when it goes. This reads each
 * click back from the rows: a row whose `aria-expanded` differs from what it was given is a
 * person's choice, and `opened` keeps it.
 */
function useKeepOpened(given: Map<string, boolean>) {
  const root = useRef<HTMLDivElement>(null);
  const latest = useRef(given);
  latest.current = given;
  useLayoutEffect(() => {
    if (!root.current) return;
    const watch = new MutationObserver(records => {
      for (const {target} of records) {
        const row = target as Element;
        const id = row.querySelector('[data-node]')?.getAttribute('data-node');
        const isOpen = row.getAttribute('aria-expanded') === 'true';
        // Against the choice already kept, too: a second click can come before the next draw.
        if (id && (opened.get(id) ?? latest.current.get(id)) !== isOpen) opened.set(id, isOpen);
      }
    });
    watch.observe(root.current, {subtree: true, attributes: true, attributeFilter: ['aria-expanded']});
    return () => watch.disconnect();
  });
  return root;
}

export function TreeTab({title, board, filter, onFilter}: TabProps) {
  const fleet = board as Fleet;
  const {repos, loose, looseTeams, unowned} = treeRows(fleet, filter);
  const given = new Map<string, boolean>();
  const make: Make = (id, open, label, children) => {
    const isExpanded = opened.get(id) ?? open;
    given.set(id, isExpanded);
    return {id, label, isExpanded, children: children()};
  };
  const items = [
    ...repos.map(repo => repoItem(make, repo, fleet.given)),
    ...(loose.length + looseTeams.length
      ? [make('loose', true,
          <Row id="loose" facts={`${plural(looseTeams.reduce((n, t) => n + t.rows.length, loose.length), 'agent')} · their host has not placed them yet`}>
            <Text weight="semibold">Outside a known worktree</Text>
          </Row>,
          () => [
            ...loose.map(agent => agentItem(make, 'loose', agent)),
            ...looseTeams.map(team => teamItem(make, 'loose', team, 0, () => team.rows.map(agent => agentItem(make, 'loose', agent)))),
          ])]
      : []),
    ...(unowned.length
      ? [make('unowned', false,
          <Row id="unowned" facts="never claimed, or their agent is retired or gone">
            <Text weight="semibold">{`${plural(unowned.length, 'open task')} need${unowned.length === 1 ? 's' : ''} an owner`}</Text>
          </Row>,
          () => unowned.map(task => taskItem('unowned', task)))]
      : []),
  ];
  const root = useKeepOpened(given);
  const shown = useGrowing(rowCount(items));
  return (
    <Page title={title} summary="Each repository, its worktrees, who works in them and on what." filter={filter} onFilter={onFilter}>
      <VStack ref={root}>
        {items.length ? (
          <TreeList density="compact" items={firstRows(items, shown)} />
        ) : filter.trim() ? (
          <EmptyState headingLevel={2} title="Nothing matches the filter" description="Clear the filter to see the whole fleet." />
        ) : (
          <EmptyState headingLevel={2} title="No worktrees reported yet" description="Each host agent scans its repositories every 5 minutes; the tree fills in after the first scan." />
        )}
      </VStack>
    </Page>
  );
}
