import assert from 'node:assert/strict';
import {test} from 'node:test';
import {column, kanbanCards, matching, yoursFirst, type Fleet} from '../src/kanban.ts';

const AT = '2026-01-01T00:00:00Z';
const NOW = Date.parse('2026-01-01T12:00:00Z');
const agent = (state = 'idle') => ({state, host: 'h', since: AT});
const task = (kind: string, rest: object = {}) => ({since: AT, phase: {kind, ...rest}});
const fleet = (rest: Partial<Fleet>): Fleet => ({agents: {}, tasks: {}, ...rest});
const columns = (s: Fleet) => Object.fromEntries(kanbanCards(s, NOW).map(c => [c.askId ?? c.id ?? c.agent, c.col]));

// Every open ask is listed, and no idle agent that asked nothing.
test('every open ask is its own card, and an idle agent that asked nothing is not waiting on you', () => {
  const url = 'http://h:1/product/design/very/long';
  const cards = kanbanCards(
    fleet({
      tasks: {'task:r/1': task('owned', {owner: 'a1', sub: 'working'})},
      agents: {a1: agent(), a2: agent(), a3: agent()},
      episodes: {a2: {cause: 'waiting', detail: 'idle, nothing blocking on screen', since: AT}},
      asks: {
        x1: {task: 'task:r/1', by: 'a1', question: `see ${url}`, since: AT},
        x2: {task: 'task:r/1', by: 'a1', question: 'second', since: '2026-01-01T01:00:00Z'},
        x3: {task: null, by: 'a3', question: 'no task', since: '2026-01-01T02:00:00Z'},
      },
    }),
    NOW,
  );
  const you = column(cards, 'you');
  assert.deepEqual(you.map(c => c.askId), ['x1', 'x2', 'x3']);
  assert.ok(you[0].ask!.question.includes(url));
  assert.ok(!cards.some(c => c.col !== 'you' && (c.id === 'task:r/1' || c.agent === 'a3')), 'no second card');
  assert.equal(cards.find(c => c.agent === 'a2')!.col, 'idle');
});

test('the first rule that matches picks the column', () => {
  const owned = (owner: string) => task('owned', {owner, sub: 'working'});
  const s = fleet({
    agents: {w: agent('working'), b: agent('blocked'), p: agent(), r: agent('working'), q: agent()},
    tasks: {
      working: owned('w'),
      blocked: owned('b'),
      prompt: owned('p'),
      review: {...owned('r'), url: 'https://example.com/o/r/pull/3'},
      waits: {...owned('q'), blocked_by: ['working']},
      orphan: task('orphaned', {last_owner: 'gone'}),
      done: task('finished', {outcome: 'completed', last_owner: 'w'}),
      old: {...task('finished', {outcome: 'completed'}), since: '2025-12-30T00:00:00Z'},
    },
    episodes: {p: {cause: 'permission', detail: 'run a command', since: AT}},
    queued: {next: {by: 'w', since: AT, request: {target: 'next', host: 'h'}}, left: {by: 'w', since: AT, phase: {phase: 'left'}, request: {target: 'left', host: 'h'}}},
  });
  assert.deepEqual(columns(s), {working: 'working', blocked: 'blocked', prompt: 'you', review: 'review', waits: 'blocked', orphan: 'owner', done: 'done', next: 'queued'});
});

test('a column is oldest first, done is newest first, and the filter reads what a card shows', () => {
  const s = fleet({
    agents: {a: agent(), b: agent()},
    tasks: {
      one: task('finished', {outcome: 'completed'}),
      two: {...task('finished', {outcome: 'completed'}), since: '2026-01-01T06:00:00Z', title: 'Export to CSV'},
    },
  });
  const cards = kanbanCards(s, NOW);
  assert.deepEqual(column(cards, 'done').map(c => c.id), ['two', 'one']);
  assert.deepEqual(matching(cards, s, ' csv ').map(c => c.id), ['two']);
  assert.equal(matching(cards, s, '').length, cards.length);
});

test('a question another card passes on has no card of its own, and its task keeps one', () => {
  const s = fleet({
    agents: {w: agent('working'), lead: agent()},
    tasks: {'task:r/1': task('owned', {owner: 'w', sub: 'working'})},
    asks: {low: {task: 'task:r/1', by: 'w', question: '?', since: AT}, card: {by: 'lead', question: '?', since: AT}},
    passed: {low: 'card'},
  });
  assert.deepEqual(columns(s), {card: 'you', 'task:r/1': 'working'});
  // The card withdrawn: the question is its lead's again.
  assert.deepEqual(columns({...s, passed: undefined, asks: {low: s.asks!.low}}), {low: 'you', lead: 'idle'});
});

test('a lead’s question comes after the person’s and is not in their count', () => {
  const ask = (since: string) => ({by: 'a', question: '?', since});
  const cards = column(kanbanCards(fleet({asks: {low: ask(AT), mine: ask('2026-01-01T01:00:00Z')}}), NOW), 'you');
  const drawn = yoursFirst(cards, new Set(['mine']));
  assert.deepEqual([drawn.cards.map(c => c.askId), drawn.yours], [['mine', 'low'], 1]);
});

test('a question whose answer is on its way keeps its card and leaves the count', () => {
  const ask = (since: string) => ({by: 'a', question: '?', since});
  const cards = column(kanbanCards(fleet({asks: {one: ask(AT), two: ask('2026-01-01T01:00:00Z')}}), NOW), 'you');
  const drawn = yoursFirst(cards, new Set(['one', 'two']), new Set(['one']));
  assert.deepEqual([drawn.cards.length, drawn.yours], [2, 1]);
});
