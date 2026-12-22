import {useLayoutEffect, useRef, type ReactNode} from 'react';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import {TreeList, type TreeListItemData} from '@astryxdesign/core/TreeList';
import {ago, mb, plural, type Fleet} from '../fleet.ts';
import {webUrl} from '../inbox.ts';
import {opened} from '../opened.ts';
import {treeRows, type AgentRow, type RepoRow, type TaskRow, type WorktreeRow} from '../tree.ts';
import {Flags, Hint, Path, State} from './marks.tsx';
import {Page, useFilter} from './Page.tsx';

/** A row: its marks on one line that wraps, its facts under it. `id` names it for `opened`. */
function Row({id, children, facts}: {id: string; children: ReactNode; facts?: ReactNode}) {
  return (
    <VStack gap={0.5} data-node={id}>
      <HStack gap={2} vAlign="center" wrap="wrap">{children}</HStack>
      {facts && <Text type="supporting" color="secondary" wordBreak="break-word">{facts}</Text>}
    </VStack>
  );
}

const Name = ({children, isStrong}: {children: string; isStrong?: boolean}) => (
  <Text type={isStrong ? 'body' : 'code'} weight={isStrong ? 'semibold' : undefined} wordBreak="break-all">{children}</Text>
);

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
        <Name>{task.name}</Name>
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
      <State state={agent.state} />
      <Name>{agent.name}</Name>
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
        <Name>{row.branch}</Name>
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

function repoItem(make: Make, repo: RepoRow): TreeListItemData {
  const id = `r:${repo.key}`;
  const quiet = `q:${repo.key}`;
  const label = (
    <Row id={id} facts={`${repo.host} · ${plural(repo.worktrees, 'worktree')} · ${plural(repo.agents, 'agent')}`}>
      <Name isStrong>{repo.name}</Name>
      {!!repo.working && <Hint color="green" label={`${repo.working} working`} />}
      {!!repo.unsaved && <Hint color="orange" label={`${repo.unsaved} unsaved`} />}
      {!!repo.findings && <Hint label={plural(repo.findings, 'finding')} />}
    </Row>
  );
  return make(id, true, label, () => [
    ...repo.active.map(row => worktreeItem(make, row)),
    ...(repo.quiet.length
      ? [make(quiet, false,
          <Row id={quiet} facts="no agent, nothing unsaved, no findings">
            <Text color="secondary">{plural(repo.quiet.length, 'quiet worktree')}</Text>
          </Row>,
          () => repo.quiet.map(row => worktreeItem(make, row)))]
      : []),
  ]);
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

export function TreeTab({fleet}: {fleet: Fleet}) {
  const filter = useFilter();
  const {repos, loose, unowned} = treeRows(fleet, filter);
  const given = new Map<string, boolean>();
  const make: Make = (id, open, label, children) => {
    const isExpanded = opened.get(id) ?? open;
    given.set(id, isExpanded);
    return {id, label, isExpanded, children: children()};
  };
  const items = [
    ...repos.map(repo => repoItem(make, repo)),
    ...(loose.length
      ? [make('loose', true,
          <Row id="loose" facts={`${plural(loose.length, 'agent')} · their host has not placed them yet`}>
            <Text weight="semibold">Outside a known worktree</Text>
          </Row>,
          () => loose.map(agent => agentItem(make, 'loose', agent)))]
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
  return (
    <Page title="Tree" description="Each repository, its worktrees, who works in them and on what.">
      <VStack ref={root}>
        {items.length ? (
          <TreeList density="compact" items={items} />
        ) : filter.trim() ? (
          <EmptyState headingLevel={2} title="Nothing matches the filter" description="Clear the filter to see the whole fleet." />
        ) : (
          <EmptyState headingLevel={2} title="No worktrees reported yet" description="Each host agent scans its repositories every 5 minutes; the tree fills in after the first scan." />
        )}
      </VStack>
    </Page>
  );
}
