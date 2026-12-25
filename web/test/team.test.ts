import assert from 'node:assert/strict';
import {test} from 'node:test';
import type {AgentRow} from '../src/tables.ts';
import {taskChoices, taskRows} from '../src/tables.ts';
import {NO_VIEW} from '../src/taskView.ts';
import {named, summary, teams} from '../src/team.ts';

const row = (id: string, more: Partial<AgentRow> = {}): AgentRow => ({id, state: 'idle', since: '', tasks: [], role: '', lead: '', branch: '', host: 'h', findings: [], ...more});
const all = [
  row('spare'),
  row('lead', {role: 'domain-lead'}),
  row('root', {role: 'root-coordinator'}),
  row('busy', {state: 'working'}),
  row('asks'),
  row('stopped', {state: 'blocked', stuck: {cause: 'quota', detail: 'resets at 16:00'}}),
  row('quiet', {stuck: {cause: 'waiting'}}),
];
const under = {busy: 'lead', asks: 'lead', stopped: 'lead', quiet: 'lead'};

test('the top rows are the seats and those on their own, each lead with its team summed up', () => {
  const {rows, found} = teams(all, all, under, {q: {by: 'asks'}});
  assert.deepEqual(rows.map(r => r.id), ['root', 'lead', 'spare']);
  assert.deepEqual(rows[1].children?.map(r => r.id), ['busy', 'asks', 'stopped', 'quiet']);
  assert.deepEqual(rows[1].team, {words: 'team of 4 · 1 working · 1 waiting · 1 idle · 1 stuck', wrong: 'stopped: resets at 16:00'});
  assert.deepEqual(found, []);
});

test('a filter finds a folded agent, and names its team to open', () => {
  const {rows, found} = teams(all, [all[3]], under);
  assert.deepEqual(rows.map(r => r.id), ['lead']);
  assert.deepEqual(rows[0].children?.map(r => r.id), ['busy']);
  assert.deepEqual(found, ['lead']);
  // Only the lead matches: its whole team stays behind it, folded.
  const lead = teams(all, [all[1]], under);
  assert.equal(lead.rows[0].children?.length, 4);
  assert.deepEqual(lead.found, []);
});

test('an agent whose seat is not listed stands by itself', () => {
  assert.deepEqual(teams([all[3]], [all[3]], under).rows.map(r => r.id), ['busy']);
});

test('a finding that needs the person is what is wrong when nothing is stuck', () => {
  assert.equal(summary([row('a/b/c', {findings: [{kind: 'bug', label: 'bug', details: [], needsYou: true}]})]).wrong, 'c: bug');
});

test('a card names the seat, and keeps the agent for its details; a gone agent stands under its task’s lead', () => {
  const board = {under: {'a/s/worker': 'a/s/lead', 'a/s/impl-lead': 'a/s/lead'}, state: {agents: {'a/s/worker': {}, 'a/s/lead': {}, 'a/s/spare': {}}}};
  assert.deepEqual(named(board, 'a/s/worker'), {head: 'lead', member: 'worker'});
  assert.deepEqual(named(board, 'a/s/lead'), {head: 'lead', member: undefined});
  assert.deepEqual(named(board, 'a/s/spare'), {head: 'spare', member: undefined});
  assert.deepEqual(named(board, 'a/s/gone', 'a/s/impl-lead'), {head: 'lead', member: 'gone'});
});

test('a task is listed, sorted and filtered by its lead, and an agent’s kept link still finds it', () => {
  const since = new Date().toISOString();
  const board = {under: {'a/s/worker': 'a/s/lead'}, state: {agents: {'a/s/worker': {}, 'a/s/lead': {}}, tasks: {'task:p/1': {title: 't', since, phase: {kind: 'owned', owner: 'a/s/worker'}}}}} as never;
  const [row] = taskRows(board, '', false, Date.now()).rows;
  assert.deepEqual([row.head, row.owner], ['a/s/lead', 'a/s/worker']);
  assert.deepEqual(taskChoices(board, NO_VIEW).owner, ['a/s/lead']);
  for (const owner of ['a/s/lead', 'a/s/worker']) assert.equal(taskRows(board, '', false, Date.now(), {...NO_VIEW, owner: [owner]}).rows.length, 1);
  assert.equal(taskRows(board, 'worker', false, Date.now()).rows.length, 1);
});
