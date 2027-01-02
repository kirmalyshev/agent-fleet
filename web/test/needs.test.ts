// What needs the person, in lines (#3299): which lines there are, their order and their words.
import assert from 'node:assert/strict';
import {test} from 'node:test';
import type {Board} from '../src/board.ts';
import type {GoalPage, InboxWait} from '../src/goals.ts';
import type {Item} from '../src/inbox.ts';
import {asking, needsOf, needsPerson, sinceDay} from '../src/needs.ts';

const goal = {id: 'goal:bread', text: 'Bread is sold online.'};
const item = (id: string, since: string, more: Partial<Item> = {}): Item => ({id, ask: {by: 'agent:h/s/lead', question: `Question ${id}?`, since}, ...more});
const board = (inbox: Item[], waiting: InboxWait[] = []) => ({inbox, state: {tasks: {}}, goals: {waiting}}) as unknown as Board;
const none = {pages: {}, mine: {}, isStageWait: (what: string) => what === 'The summary'};

test('a goal\'s own questions come first, then the Inbox\'s in its order', () => {
  const needs = needsOf(
    board([item('late', '2027-01-02T10:00:00Z'), item('early', '2027-01-01T10:00:00Z', {goal}), item('blocks', '2027-01-03T10:00:00Z', {blocks: true})], [{kind: 'close', goal, by: 'lead'}]),
    none,
  );
  assert.deepEqual(needs.map(n => n.ask), ['Close this goal as reached?', 'Question blocks?', 'Question early?', 'Question late?']);
  assert.deepEqual(needs.map(n => n.goal?.id), ['goal:bread', undefined, 'goal:bread', undefined]);
});

test('an answered question is no line, but for the open one, which needs nobody', () => {
  const answered = item('a', '2027-01-01T10:00:00Z', {answer: {answer: 'Yes'}});
  assert.deepEqual(needsOf(board([answered]), none), []);
  const [kept] = needsOf(board([answered]), {...none, open: 'a'});
  assert.equal(needsPerson(kept!), false);
});

test('an answer on its way, pressed here or elsewhere, is not counted', () => {
  const pending = {answer: 'Yes', approve: false, held: 'h', until: '2027-01-01T10:00:05Z'};
  const mine = {b: {ask: 'b', press: 'p', answer: 'Yes', approve: false, phase: 'saved' as const, attempt: 1, held: 'h', until: pending.until}};
  const needs = needsOf(board([item('a', '2027-01-01T10:00:00Z', {pending}), item('b', '2027-01-01T11:00:00Z'), item('c', '2027-01-01T12:00:00Z')]), {...none, mine});
  assert.deepEqual(needs.map(needsPerson), [false, false, true]);
});

test('a press the hub did not take needs the person again, and says so', () => {
  const mine = {a: {ask: 'a', press: 'p', answer: 'Yes', approve: false, phase: 'failed' as const, attempt: 1, error: 'the log is locked'}};
  const needs = needsOf(board([item('a', '2027-01-01T10:00:00Z'), item('b', '2027-01-01T11:00:00Z')]), {...none, mine});
  assert.deepEqual(needs.map(needsPerson), [true, true]);
  assert.deepEqual(needs.map(n => n.is === 'question' && n.isNotSent), [true, false]);
});

test('a question the hub lists no more, kept for a press that failed, is no line, but for the open one, which needs nobody', () => {
  const mine = {a: {ask: 'a', press: 'p', answer: 'Yes', approve: false, phase: 'failed' as const, attempt: 1, error: 'a is already answered'}};
  const kept = item('a', '2027-01-01T10:00:00Z', {isKept: true});
  assert.deepEqual(needsOf(board([kept]), {...none, mine}), []);
  assert.deepEqual(needsOf(board([kept]), {...none, mine, open: 'a'}).map(needsPerson), [false]);
});

test('a change says what it changes, and since when, once the goal\'s page is here', () => {
  const of = board([], [{kind: 'change', goal, by: 'lead'}]);
  assert.deepEqual(asking(of), ['goal:bread']);
  const before = needsOf(of, none)[0]!;
  assert.deepEqual([before.ask, before.since], ['Change the words of this goal?', undefined]);
  const page = {change: {at: '2026-12-30T20:00:00Z', diff: {known: {was: [], now: []}}}} as unknown as GoalPage;
  const after = needsOf(of, {...none, pages: {'goal:bread': page}})[0]!;
  assert.deepEqual([after.ask, after.since], ['Change when this goal counts as reached?', '2026-12-30T20:00:00Z']);
  assert.equal(after.key, before.key);
});

test('a wait names its pull request, and the goal\'s stages are told from other waits', () => {
  const wait = (what: string, pr?: {number: number; url: string}): InboxWait => ({kind: 'wait', goal, what, pr, since: '2027-01-01T10:00:00Z'});
  const needs = needsOf(board([], [wait('check the words', {number: 7, url: 'https://example.com/7'}), wait('The summary'), wait('Order the flour')]), none);
  assert.deepEqual(needs.map(n => n.ask), ['Look at PR #7: check the words', 'The summary', 'Order the flour']);
  assert.deepEqual(needs.map(n => n.is === 'wait' && n.isStage), [false, true, false]);
  assert.deepEqual(asking(board([], [wait('The summary')])), []);
});

test('the day is the reader\'s own', () => {
  const now = new Date(2027, 0, 1, 0, 30).getTime();
  assert.equal(sinceDay(new Date(2027, 0, 1, 0, 10).toISOString(), now), 'since today');
  assert.equal(sinceDay(new Date(2026, 11, 31, 23, 50).toISOString(), now), 'since 31 December');
});
