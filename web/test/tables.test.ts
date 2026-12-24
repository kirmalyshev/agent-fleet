import assert from 'node:assert/strict';
import {test} from 'node:test';
import type {Board} from '../src/board.ts';
import {agentRows, findingTags, gateRows, megabytes, outsideRows, taskChoices, taskRows} from '../src/tables.ts';
import {NO_OWNER, NO_VIEW, type SortKey, type TaskView} from '../src/taskView.ts';

const NOW = Date.parse('2026-01-31T00:00:00Z');
const day = (n: number) => new Date(NOW - n * 864e5).toISOString();
const owned = (owner: string) => ({kind: 'owned', owner, sub: 'working'});
const ended = (last_owner: string) => ({kind: 'finished', outcome: 'completed', last_owner});

const board: Board = {
  state: {
    agents: {
      'agent:h/r/idle': {state: 'idle', host: 'h', since: day(1)},
      'agent:h/r/stopped': {state: 'blocked', host: 'h', since: day(1), usage: {cpu_pct: 3, rss_kb: 2048}},
      'agent:h/r/busy': {state: 'working', host: 'h', since: day(1)},
    },
    roles: {'agent:h/r/busy': {level: 'implementer', domain: 'web', lead: 'agent:h/r/idle'}},
    episodes: {'agent:h/r/stopped': {cause: 'question', detail: 'y/n'}},
    tasks: {
      'task:r/1': {phase: owned('agent:h/r/busy'), since: day(30), title: 'Open and old'},
      'task:r/2': {phase: ended('agent:h/r/busy'), since: day(2), title: 'Ended this week'},
      'task:r/3': {phase: ended('agent:h/r/busy'), since: day(20), title: 'Ended long ago'},
    } as Board['state']['tasks'],
    blockers: {b1: {task: 'task:r/1', what: 'quota'}},
    worktrees: {w: {state: {host: 'h', repo: '/src/shop', branch: 'fix-cart'}}},
    resources: {},
    mail: {},
    hosts: {},
    gates: {
      g1: {gate: 'release', project: 'shop', state: 'finished', verdict: 'red', since: day(3), lanes: {}},
      g2: {gate: 'release', project: 'shop', state: 'finished', verdict: 'red', since: day(1), lanes: {}},
    },
  },
  findings: [
    {kind: 'stale', subject: 'agent:h/r/idle', detail: 'one'},
    {kind: 'stale', subject: 'agent:h/r/idle + agent:h/r/busy', detail: 'two'},
    {kind: 'bug', subject: 'agent:h/r/busy', detail: 'three'},
  ],
  worktree_of: {'agent:h/r/busy': 'w'},
};

test('findings about a subject are one tag per kind, counted, also when two share one', () => {
  assert.deepEqual(findingTags(board.findings, 'agent:h/r/idle'), [{kind: 'stale', label: 'stale ×2', details: ['one', 'two'], needsYou: false}]);
  assert.deepEqual(findingTags(board.findings, 'agent:h/r/busy').map(t => [t.label, t.needsYou]), [['stale', false], ['bug', true]]);
});

test('agents: blocked first, with their open task, role, lead and branch', () => {
  const rows = agentRows(board, '');
  assert.deepEqual(rows.map(r => r.id), ['agent:h/r/stopped', 'agent:h/r/busy', 'agent:h/r/idle']);
  assert.deepEqual(rows[0].stuck, {cause: 'question', detail: 'y/n'});
  const busy = rows[1];
  assert.deepEqual([busy.tasks, busy.role, busy.lead, busy.branch], [[{name: 'r/1', title: 'Open and old', state: 'working', url: undefined}], 'implementer · web', 'agent:h/r/idle', 'fix-cart']);
  assert.deepEqual(agentRows(board, 'WEB').map(r => r.id), ['agent:h/r/busy']);
});

test('an agent started by hand and adopted is marked beside its role', () => {
  const spawns = {a: {adopted: true, request: {agent: 'agent:h/r/busy'}}, b: {adopted: true, request: {agent: 'agent:h/r/idle'}}};
  const rows = agentRows({...board, state: {...board.state, spawns}}, '');
  assert.deepEqual(rows.map(r => r.role), ['', 'implementer · web · adopted', 'adopted']);
});

test('tasks: open first, then ended; a week of ended ones unless all are shown', () => {
  const week = taskRows(board, '', false, NOW);
  assert.deepEqual(week.rows.map(r => r.id), ['task:r/1', 'task:r/2']);
  assert.equal(week.matched, 3);
  assert.deepEqual(week.rows[0].blockers, ['quota']);
  assert.equal(week.rows[1].owner, 'agent:h/r/busy');
  assert.deepEqual(taskRows(board, '', true, NOW).rows.map(r => r.id), ['task:r/1', 'task:r/2', 'task:r/3']);
  assert.deepEqual(taskRows(board, 'long ago', false, NOW), {rows: [], matched: 1, unfiltered: 2});
});

test('two tasks of the same moment stay in the order of their ids', () => {
  const at = day(1);
  const tasks = {'task:r/b': {phase: {kind: 'queued'}, since: at}, 'task:r/a': {phase: {kind: 'queued'}, since: at}} as Board['state']['tasks'];
  assert.deepEqual(taskRows({...board, state: {...board.state, tasks}}, '', false, NOW).rows.map(r => r.id), ['task:r/a', 'task:r/b']);
});

test('gate runs are newest first, and only the newest of a gate is current', () => {
  assert.deepEqual(gateRows(board, '').map(g => [g.id, g.isLatest]), [['g2', true], ['g1', false]]);
  assert.deepEqual(gateRows(board, 'no such'), []);
});

test('memory reads in binary units', () => {
  assert.deepEqual([megabytes(2048), megabytes(3 * 1048576)], ['2 MB', '3.0 GB']);
});

test('sessions outside the fleet: by host, longest running first, and the filter', () => {
  const unmanaged = {
    'h:2': {host: 'h', pid: 2, program: 'codex', since: day(1)},
    'h:1': {host: 'h', pid: 1, program: 'claude', cwd: '/src/shop', since: day(1), started: day(3)},
  };
  const seen = {...board, state: {...board.state, unmanaged}};
  assert.deepEqual(outsideRows(seen, ''), [
    {id: 'h:1', program: 'claude', folder: '/src/shop', host: 'h', since: day(3)},
    {id: 'h:2', program: 'codex', folder: '?', host: 'h', since: day(1)},
  ]);
  assert.deepEqual(outsideRows(seen, 'codex').map(u => u.id), ['h:2']);
  assert.deepEqual(outsideRows(board, ''), []);
});

const sorted: Board = {
  ...board,
  state: {
    ...board.state,
    tasks: {
      'task:shop/10': {phase: owned('agent:h/r/zoe'), since: day(3), title: 'beta'},
      'task:shop/9': {phase: {kind: 'queued'}, since: day(1), title: 'Gamma'},
      'task:billing/2': {phase: {kind: 'owned', owner: 'agent:h/r/amy', sub: 'input-required'}, since: day(2), title: 'alpha'},
      'task:billing/3': {phase: ended('agent:h/r/zoe'), since: day(4), title: 'delta'},
      'task:billing/4': {phase: {kind: 'finished', outcome: 'failed'}, since: day(5), title: 'epsilon'},
    } as Board['state']['tasks'],
    blockers: {b1: {task: 'task:shop/10', what: 'quota'}},
  },
};
const ids = (view: Partial<TaskView>) => taskRows(sorted, '', false, NOW, {...NO_VIEW, ...view}).rows.map(r => r.id.slice(5));
const by = (key: SortKey, isDescending = false) => ids({sort: {key, isDescending}});

test('tasks sort by every column, either way, equals keeping the tab’s own order', () => {
  assert.deepEqual(by('id'), ['billing/2', 'billing/3', 'billing/4', 'shop/9', 'shop/10']);
  assert.deepEqual(by('id', true), ['shop/10', 'shop/9', 'billing/4', 'billing/3', 'billing/2']);
  assert.deepEqual(by('title'), ['billing/2', 'shop/10', 'billing/3', 'billing/4', 'shop/9']);
  assert.deepEqual(by('title', true), ['shop/9', 'billing/4', 'billing/3', 'shop/10', 'billing/2']);
  // submitted, working, input-required, completed, failed: not by letter.
  assert.deepEqual(by('state'), ['shop/9', 'shop/10', 'billing/2', 'billing/3', 'billing/4']);
  assert.deepEqual(by('state', true), ['billing/4', 'billing/3', 'billing/2', 'shop/10', 'shop/9']);
  // amy, zoe, then those without an owner.
  assert.deepEqual(by('owner'), ['billing/2', 'shop/10', 'billing/3', 'shop/9', 'billing/4']);
  assert.deepEqual(by('owner', true), ['shop/9', 'billing/4', 'shop/10', 'billing/3', 'billing/2']);
  assert.deepEqual(by('blockers'), ['shop/9', 'billing/2', 'billing/3', 'billing/4', 'shop/10']);
  assert.deepEqual(by('blockers', true), ['shop/10', 'shop/9', 'billing/2', 'billing/3', 'billing/4']);
  // For: the shortest first, by the time and not by the words "1d" and "3d".
  assert.deepEqual(by('since'), ['shop/9', 'billing/2', 'shop/10', 'billing/3', 'billing/4']);
  assert.deepEqual(by('since', true), ['billing/4', 'billing/3', 'shop/10', 'billing/2', 'shop/9']);
});

test('tasks filter by state, owner and project, any value of one and all of the filters', () => {
  assert.deepEqual(ids({state: ['working']}), ['shop/10']);
  assert.deepEqual(ids({state: ['working', 'submitted']}), ['shop/9', 'shop/10']);
  assert.deepEqual(ids({owner: ['agent:h/r/zoe']}), ['shop/10', 'billing/3']);
  assert.deepEqual(ids({owner: [NO_OWNER]}), ['shop/9', 'billing/4']);
  assert.deepEqual(ids({project: ['billing']}), ['billing/2', 'billing/3', 'billing/4']);
  assert.deepEqual(ids({project: ['billing'], owner: ['agent:h/r/zoe']}), ['billing/3']);
  const found = taskRows(sorted, 'alpha', false, NOW, {...NO_VIEW, project: ['billing']});
  assert.deepEqual([found.rows.length, found.matched, found.unfiltered], [1, 1, 5]);
});

test('the filters offer what the tasks have, and what is set even if no task has it now', () => {
  assert.deepEqual(taskChoices(sorted, {...NO_VIEW, project: ['gone']}), {
    state: ['submitted', 'working', 'input-required', 'completed', 'failed'],
    owner: ['agent:h/r/amy', 'agent:h/r/zoe', NO_OWNER],
    project: ['billing', 'gone', 'shop'],
  });
});
