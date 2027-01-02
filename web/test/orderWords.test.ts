// The sentences of "In order" (#3299). The zone is set, as every time is said in the reader's.
import assert from 'node:assert/strict';
import {test} from 'node:test';
import type {SameWaits, Wait, Work} from '../src/goals.ts';
import {days, ending, endings, ofGoal, outsideLine, outsideSum, ownLines, stands, thingHead, when, withSteps, workLines} from '../src/orderWords.ts';

process.env.TZ = 'Europe/Berlin';
const now = Date.parse('2027-01-02T12:00:00Z');
const wait = (id: string, more: Partial<Wait> = {}): Wait => ({id, title: id, ...more});
const bank = (...tasks: Wait[]): SameWaits => ({kind: 'outside', who: 'the bank', tasks});

test('a time is said in the reader\'s zone, and a far one as its day', () => {
  assert.equal(when('2027-01-02T21:00:00Z', now), 'today, 22:00');
  assert.equal(when('2027-01-02T23:27:00Z', now), 'tomorrow, 00:27');
  assert.equal(when('2027-01-04T21:00:00Z', now), '4 January, 22:00');
  assert.equal(when('2027-01-14T21:00:00Z', now), '14 January');
});

test('several days are one span', () => {
  const at = (day: string) => `${day}T12:00:00Z`;
  assert.equal(days([at('2027-01-04')], now), '4 January');
  assert.equal(days([at('2027-01-04'), at('2027-01-03'), at('2027-01-04')], now), '3 and 4 January');
  assert.equal(days([at('2027-01-02'), at('2027-01-05'), at('2027-01-03')], now), '2 to 5 January');
  assert.equal(days([at('2026-12-30'), at('2027-01-02')], now), '30 December and 2 January');
});

test('a goal\'s line says "held" once, and its end before its reason', () => {
  const held = {line: 'stuck', text: 'Held: not before the new week', since: '2027-01-01T12:00:00Z'} as const;
  assert.deepEqual(stands({...held, until: '2027-01-04T21:00:00Z'}, now), {tone: 'still', head: 'Stands still', rest: ' until 4 January, 22:00. Held: not before the new week.'});
  const past = stands({...held, until: '2027-01-01T21:00:00Z'}, now);
  assert.deepEqual(past, {tone: 'still', head: 'Stands still.', rest: ' Held: not before the new week, since 1 January.'});
  assert.equal(stands({line: 'moves', text: '1 agent at work'}, now).rest, ' 1 agent is at work.');
  assert.equal(stands({line: 'moves', text: '3 finished since yesterday'}, now).rest, ' 3 finished since yesterday.');
  const paused = stands({line: 'paused', text: 'Paused by you', rest: 'the bank'}, now);
  assert.equal(paused.head + paused.rest, 'Paused by you: the bank.');
});

test('only a wait that ends by itself on a recorded time leaves nothing to do', () => {
  const until = '2027-01-14T12:00:00Z';
  assert.deepEqual(ending('time', wait('a', {until, looks: 'lead'}), now), {says: 'Ends by itself on 14 January. Then lead looks. Nothing for you to do.', isLost: false});
  assert.deepEqual(ending('outside', wait('a', {until, looks: 'lead', ends: 'until they sign'}), now), {says: 'lead looks again on 14 January. Until they sign.', isLost: false});
  assert.deepEqual(ending('outside', wait('a', {ends: 'they sign'}), now), {says: 'Until they sign.', isLost: true});
  const past = wait('a', {until: '2027-01-01T12:00:00Z', past: true, looks: 'lead'});
  for (const kind of ['time', 'outside'] as const) assert.doesNotMatch(ending(kind, past, now).says, /Nothing for you/);
  const time = {kind: 'time', tasks: [wait('a', {until}), wait('b', {until: '2027-01-07T12:00:00Z'})]} as const;
  assert.equal(endings(time as never, now).says, 'End by themselves on 7 and 14 January. Nothing for you to do.');
  assert.doesNotMatch(endings({...time, tasks: [...time.tasks, past]} as never, now).says, /Nothing for you/);
  assert.equal(endings(bank(wait('a', {until}), wait('b')), now).says, 'Looked at again on 14 January, 1 with no day.');
  assert.equal(endings(bank(wait('a'), wait('b')), now).isLost, true);
});

test('a goal takes its own of what waits outside, and its line names the longest', () => {
  const all: SameWaits[] = [bank(wait('a', {goal: 'goal:x', since: '2026-12-31T12:00:00Z'}), wait('b')), {kind: 'time', tasks: [wait('c', {goal: 'goal:x', until: '2027-01-14T12:00:00Z'})]}];
  assert.equal(outsideSum(all), '2 things hold 3 tasks');
  const mine = ofGoal(all, 'goal:x');
  assert.deepEqual(mine.map(w => w.tasks.map(t => t.id)), [['a'], ['c']]);
  assert.equal(outsideLine(mine, now), 'the bank, since 31 December, and 1 more.');
  assert.equal(outsideLine(mine.slice(1), now), 'days that must pass first, until 14 January.');
  assert.deepEqual(mine.map(thingHead), ['The bank', 'Days that must pass first']);
  assert.deepEqual(ofGoal(all, 'goal:y'), []);
});

test('work is a line each, and one line for what rests', () => {
  const t = (id: string, does: Work['does'], agent = 'agent:h/s/ann', of?: number): Work => ({id, title: id, does, agent, of});
  const none = new Set<string>();
  const lines = workLines([t('a', 'rests'), t('b', 'works'), t('c', 'rests')], none);
  assert.deepEqual(lines.map(l => [l.rows.map(r => r.id).join(), l.says]), [['b', ''], ['a,c', 'have an agent that rests at this moment']]);
  assert.equal(lines[0]!.rows[0]!.says, 'ann is at work');
  const [all] = workLines([t('a', 'shared', undefined, 2), t('b', 'shared', undefined, 2)], none);
  assert.equal(all!.note!.says, 'has all 2 and is at work. Which one it does now is not recorded.');
  assert.equal(workLines([t('a', 'shared', undefined, 2)], none)[0]!.rows[0]!.says, 'ann is at work, on this or another of its 2');
});

test('"waits for your answer" stands only beside an open card', () => {
  const work: Work[] = [{id: 'a', title: 'a', does: 'asks'}];
  const says = (asked: string[]) => workLines(work, new Set(asked))[0]!.rows[0]!.says;
  assert.equal(says(['a']), 'waits for your answer');
  assert.equal(says(['b']), undefined);
  assert.equal(says([]), undefined);
});

test('what waits for our own work is a line a reason, and what is past its date comes first', () => {
  const own: SameWaits[] = [
    {kind: 'task', tasks: [wait('a', {after: 'The plan'}), wait('b', {after: 'The plan'})]},
    {kind: 'who', who: 'ann', tasks: [wait('c', {until: '2027-01-01T12:00:00Z', past: true}), wait('d', {until: '2027-01-14T12:00:00Z'})]},
    {kind: 'not-said', tasks: [wait('e', {ends: 'Monday'})]},
  ];
  const lines = ownLines(own, now);
  assert.deepEqual(lines.map(l => l.rows.map(r => r.id).join()), ['c', 'a,b', 'd', 'e']);
  assert.equal(lines[1]!.says, 'wait for another task');
  assert.deepEqual(lines.flatMap(l => l.rows.map(r => r.says)), ['for ann, past its date, 1 January, and still held', 'after “The plan”', 'after “The plan”', 'for ann, until 14 January', 'not said for whom, until Monday']);
});

test('a step of the person is theirs in the bar, and the sum stays', () => {
  const way = {done: 7, working: 1, yours: 0, held: 2, todo: 0};
  assert.deepEqual(withSteps(way, 1), {...way, yours: 1, held: 1});
  assert.deepEqual(withSteps(way, 0), way);
  assert.deepEqual(withSteps({...way, held: 0}, 1), {...way, held: 0}, 'never below nothing');
});
