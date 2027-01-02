import assert from 'node:assert/strict';
import {test} from 'node:test';
import {kindsOf, lineOf, type Names} from '../src/names.ts';
import {overviewOf} from '../src/overview.ts';
import {didOf, diskOf, fieldOf, namesOf} from './fieldFixture.ts';

const week = didOf().kinds!.periods[0];
const TODAY = '2026-03-22';

test('the lists stand in the agreed order, a part under its whole', () => {
  const kinds = kindsOf(namesOf(), TODAY, week);
  assert.deepEqual(kinds.map(k => `${k.isPart ? '  ' : ''}${k.title}`), [
    'Goals reached', '  2 still open', 'Your decisions', 'Tasks finished', '  5 of them ended with a report, no change seen',
    'Changes merged', '  52 of them first sent back by another agent', 'Agents’ folders cleaned up', 'Questions settled by agents, not by you',
  ]);
  assert.equal(kinds.find(k => k.id === 'tasks')!.marked, 'The 8 that asked you');
});

test('every box and every linked number leads to a list there is', () => {
  const {boxes, row} = overviewOf(didOf(), fieldOf(), diskOf())!;
  const ids = new Set([...kindsOf(namesOf(), TODAY, week).map(k => k.id), 'tokens']);
  assert.deepEqual([...boxes, ...row].filter(({to}) => to && !ids.has(to)), []);
});

test('a list with nothing in it is not there, and one of a newer hub is passed over', () => {
  const names = {lists: {made_up: {n: 1, rows: []}}} as unknown as Names;
  assert.deepEqual(kindsOf(names, TODAY), []);
});

test('while no goal is reached the open ones stand there', () => {
  const {goals_open} = namesOf().lists;
  assert.deepEqual(kindsOf({lists: {goals_open}}, TODAY).map(k => [k.id, k.title, k.isPart]), [['goals', 'Goals, still open', false]]);
});

test('a line says only what the hub said', () => {
  const at = '2026-03-22T06:59:00Z';
  assert.deepEqual(lineOf('folders', {id: 'a', at: '2026-03-21T06:59:00Z', project: 'p'}, TODAY), {key: 'a 2026-03-21T06:59:00Z', name: 'a', about: '21 Mar 06:59 · p'});
  assert.equal(lineOf('folders', {id: 'a', at, bytes: 1.4e9}, TODAY).about, 'Today 06:59 · 1.4 GB');
  assert.equal(lineOf('settled', {id: 'a', at, by: 'x', answered_by: 'y', said: 'No.'}, TODAY).about, 'Today 06:59 · x asked, y answered');
  assert.equal(lineOf('settled', {id: 'a', at}, TODAY).said, undefined);
  assert.equal(lineOf('tasks', {id: 'task:p/1', at}, TODAY).name, 'task:p/1');
});

test('only a web address of a task becomes a link', () => {
  const at = '2026-03-22T06:59:00Z';
  for (const list of ['tasks', 'reports'] as const) {
    for (const url of ['javascript:alert(1)', 'data:text/html,x', '//evil.example', ' https://a.example']) assert.equal(lineOf(list, {id: 'a', at, url}, TODAY).href, undefined, url);
    assert.equal(lineOf(list, {id: 'a', at, url: 'https://a.example/1'}, TODAY).href, 'https://a.example/1');
  }
});

test('who asked you is said of no day before it was known', () => {
  const row = (id: string, day: string) => ({id, at: `${day}T09:00:00Z`, asked_you: true});
  const lists = {tasks: {n: 9, rows: [row('b', '2026-02-25'), row('a', '2026-02-24')]}};
  const month = kindsOf({lists}, TODAY, week, '2026-02-25')[0]!;
  assert.deepEqual([month.marked, month.lines.map(line => line.mark)], [undefined, ['asked you', undefined]]);
  const known = kindsOf({lists}, TODAY, week)[0]!;
  assert.deepEqual([known.marked, known.lines.map(line => line.mark)], ['The 8 that asked you', ['asked you', 'asked you']]);
});
