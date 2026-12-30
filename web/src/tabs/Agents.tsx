import {createContext, useContext, useMemo, useState, type ReactNode} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {pixel, proportional, Table, useTableTreeData, useTableTreeState, type TableColumn} from '@astryxdesign/core/Table';
import {Heading, Text} from '@astryxdesign/core/Text';
import {age} from '../board.ts';
import {AgentLink} from '../agentLink.tsx';
import {Cell, Tag} from '../Cells.tsx';
import {AgentState} from '../StateMark.tsx';
import {shortId} from '../findings.ts';
import {Page} from '../Page.tsx';
import {agentRows, megabytes, outsideRows, type OutsideRow} from '../tables.ts';
import {load, save, TEAMS} from '../storage.ts';
import {teams, type TeamRow} from '../team.ts';
import {useGrowing} from '../useGrowing.ts';
import {Gone, Marked, TaskList} from './marks.tsx';
import type {TabProps} from './tab.ts';
import {count as tokenCount, partialWords, priceNote, type OnBoard} from '../tokens.ts';

type Row = TeamRow & Record<string, unknown>;

/** What each lead's team used; a cell is drawn by the table, which passes it no more than its row. */
const Used = createContext<OnBoard | undefined>(undefined);

const TeamTokens = ({id}: {id: string}) => {
  const tokens = useContext(Used);
  const sum = tokens?.teams[id];
  if (!sum) return null;
  const out = `${tokenCount(sum.output)} out${sum.partial?.length ? ' *' : ''}`;
  // With a price the line has no room for the input: the row stays three lines.
  const words = sum.price ? `${tokens.team_days} days: ${out} · ${sum.price}` : `team, ${tokens.team_days} days: ${out} · ${tokenCount(sum.input)} in`;
  return <Text type="supporting" color="secondary">{words}</Text>;
};

/** The agent the address names (`#agents/<id>`): a cell is passed no more than its row. */
const Asked = createContext<string | null>(null);

function Name({id, children}: {id: string; children: ReactNode}) {
  return (
    <Marked isMarked={useContext(Asked) === id}>
      <VStack gap={0.5}>
        <Text display="block"><AgentLink agent={id} isHere /></Text>
        {children}
      </VStack>
    </Marked>
  );
}

/** A lead's team in one line, and what is wrong in it in another. */
const Team = ({a}: {a: Row}) =>
  a.team ? (
    <VStack gap={0}>
      <Text type="supporting" color="secondary">{a.team.words}</Text>
      <TeamTokens id={a.id} />
      {a.team.wrong && <Text type="supporting" maxLines={2} style={{color: 'var(--color-text-orange)'}}>{a.team.wrong}</Text>}
    </VStack>
  ) : null;

const tasks = (a: Row) => <TaskList tasks={a.tasks} />;

// Numbers and the state have fixed widths; the names share the rest by weight. The table is at least
// the fixed widths plus max(minWidth / weight) x the sum of weights: 1440 px beside the menu holds it.
const COLUMNS: TableColumn<Row>[] = [
  {
    key: 'id',
    header: 'Agent',
    width: proportional(2.4, {minWidth: 224}),
    renderCell: a => (
      <Name id={a.id}>
        <Team a={a} />
      </Name>
    ),
  },
  {
    key: 'state',
    header: 'State',
    width: pixel(128),
    renderCell: a => (
      <HStack gap={1} wrap="wrap" vAlign="center">
        <AgentState state={a.state} word={a.waits} />
        {a.stuck && <Tag label={a.stuck.cause} detail={a.stuck.detail} color="yellow" />}
      </HStack>
    ),
  },
  {key: 'since', header: 'For', align: 'end', width: pixel(68), renderCell: a => age(Date.now() - Date.parse(a.since))},
  {key: 'cpu', header: 'CPU', align: 'end', width: pixel(56), renderCell: a => (a.usage?.cpu_pct != null ? `${a.usage.cpu_pct}%` : '–')},
  {key: 'memory', header: 'Memory', align: 'end', width: pixel(84), renderCell: a => (a.usage?.rss_kb != null ? megabytes(a.usage.rss_kb) : '–')},
  {key: 'task', header: 'Task', width: proportional(1.5, {minWidth: 120}), renderCell: tasks},
  {key: 'role', header: 'Role', width: proportional(1.3, {minWidth: 104}), renderCell: a => <Cell>{a.role}</Cell>},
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
      <Name id={a.id}>
        <Team a={a} />
        {tasks(a)}
      </Name>
    ),
  },
  // A phone's system font can be wider than the page's own: the longest tag and the Memory header get more room.
  ...COLUMNS.filter(c => !['id', 'task', 'branch', 'host'].includes(c.key)).map(c => (c.key === 'findings' ? {...c, width: pixel(184)} : c.key === 'memory' ? {...c, width: pixel(100)} : c)),
];

type Outside = OutsideRow & Record<string, unknown>;

const OUTSIDE_COLUMNS: TableColumn<Outside>[] = [
  {key: 'program', header: 'Program', width: pixel(96), renderCell: u => <Cell>{u.program}</Cell>},
  {key: 'folder', header: 'Folder', width: proportional(1, {minWidth: 120}), renderCell: u => <Cell isCode>{u.folder}</Cell>},
  {key: 'host', header: 'Host', width: pixel(96), renderCell: u => <Cell>{u.host}</Cell>},
  {key: 'since', header: 'For', align: 'end', width: pixel(88), renderCell: u => age(Date.now() - Date.parse(u.since))},
];

/**
 * Which teams are open. What a person opened is kept over a reload; a team the filter opened is
 * closed again with the filter, unless the person opened it themself.
 */
function useOpenTeams(filter: string, found: string[]) {
  const [kept, setKept] = useState<ReadonlySet<string>>(() => new Set((load(TEAMS) ?? '').split('\n').filter(Boolean)));
  const [shut, setShut] = useState<{filter: string; ids: ReadonlySet<string>}>({filter, ids: new Set()});
  const closed = shut.filter === filter ? shut.ids : new Set<string>();
  const open = new Set([...kept, ...found].filter(id => !closed.has(id)));
  const change = (next: ReadonlySet<string>) => {
    const keep = new Set(kept);
    const close = new Set(closed);
    for (const id of new Set([...open, ...next])) {
      if (next.has(id) === open.has(id)) continue;
      if (next.has(id)) {
        close.delete(id);
        // Opening again what the filter had opened keeps nothing.
        if (!found.includes(id)) keep.add(id);
      } else {
        keep.delete(id);
        if (found.includes(id)) close.add(id);
      }
    }
    save(TEAMS, keep.size ? [...keep].join('\n') : null);
    setKept(keep);
    setShut({filter, ids: close});
  };
  return {open, change};
}

export function Agents({title, board, filter, onFilter, card}: TabProps) {
  const {isMobile} = useAppShellMobile();
  const all = useMemo(() => agentRows(board, ''), [board]);
  const {rows, found} = useMemo(() => {
    const matched = agentRows(board, filter);
    // The one the address names shows through the filter, and its team opens.
    const named = all.find(a => a.id === card);
    const shown = named && !matched.some(a => a.id === card) ? [...matched, named] : matched;
    const made = teams(all, shown, board.under, board.state.asks as Record<string, {by: string}>);
    const head = card ? board.under?.[card] : undefined;
    return head ? {...made, found: [...made.found, head]} : made;
  }, [all, board, filter, card]);
  const {open, change} = useOpenTeams(filter, found);
  const {visibleData, treeConfig} = useTableTreeState({data: rows as Row[], idKey: 'id', expandedIds: open, onExpandedIdsChange: change});
  const tree = useTableTreeData({...treeConfig, hasRowClickExpansion: true});
  const shown = useGrowing(visibleData.length, 8, !!card);
  const drawn = useMemo(() => visibleData.slice(0, shown), [visibleData, shown]);
  const agents = Object.values(board.state.agents) as {state?: string}[];
  const count = (...states: string[]) => agents.filter(a => states.includes(a.state ?? '')).length;
  const summary = `${agents.length} up: ${count('working')} working, ${count('idle', 'done')} idle, ${count('blocked')} blocked.`;
  const outside = outsideRows(board, filter) as Outside[];
  // Under the rows of the teams shown that have one.
  const why = partialWords(drawn.filter(r => (r as Row).team).map(r => board.tokens?.teams[(r as Row).id]));
  const hasPrice = drawn.some(r => (r as Row).team && board.tokens?.teams[(r as Row).id]?.price);
  return (
    <Page title={title} summary={summary} filter={filter} onFilter={onFilter}>
      {card && !board.state.agents[card] && <Gone says={`${shortId(card)} is not up any more.`} />}
      {!agents.length ? (
        <EmptyState headingLevel={2} title="No agents up" description="Agents appear here as soon as a host agent sees them in herdr." />
      ) : !rows.length ? (
        !outside.length && <EmptyState headingLevel={2} title="Nothing matches the filter" description="Clear the filter to see everything." />
      ) : (
        <Used value={board.tokens}>
          <Asked value={card}>
            <Table density="compact" hasHover idKey="id" data={drawn} plugins={{tree}} columns={isMobile ? PHONE_COLUMNS : COLUMNS} verticalAlign="top" />
          </Asked>
        </Used>
      )}
      {why && <Text type="supporting" color="secondary">{why}</Text>}
      {hasPrice && board.tokens?.priced && <Text type="supporting" color="secondary">{priceNote(board.tokens.priced)}</Text>}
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
