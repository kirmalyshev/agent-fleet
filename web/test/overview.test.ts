import assert from 'node:assert/strict';
import {test} from 'node:test';
import {daysSaid, overviewOf, type Did, type Period} from '../src/overview.ts';
import {didOf, diskOf, fieldOf} from './fieldFixture.ts';

const nothing: Period = {days: 7, tasks: 0, without_card: 0, settled: {all: 0, apart: 0}, sent_back: {all: 0, apart: 0}, hung: {all: 0, apart: 0}, handed: 0, closed: 0, folders: 0, goals_reached: 0};
const empty = () => ({...fieldOf(), changes: [], questions: [], tokens: {total: {output: 0}, cells: [], teams: [], projects: []}});
const did = (period: Partial<Period>, goals_open = 0): Did => ({kinds: {goals_open, periods: [{...nothing, ...period}]}});
const boxes = (period: Partial<Period>, open = 0) => overviewOf(did(period, open), empty(), null)!.boxes;

test('six boxes, in the agreed order, and the row', () => {
  const {boxes, row} = overviewOf(didOf(), fieldOf(), diskOf())!;
  assert.deepEqual(boxes.map(b => b.name), ['Time saved', 'Attention saved', 'Space freed', 'Work done', 'Your decisions', 'Goals']);
  assert.equal(boxes[3].small, '76 without a question to you, 299 changes merged');
  assert.deepEqual(row.slice(1).map(small => small.text), ['38 agents closed', '9 hung commands ended', '52 changes sent back', '11 handovers to a new agent']);
  assert.match(row[0].text, /tokens written$/);
});

test('what has not happened has no box, and nothing is a zero', () => {
  assert.deepEqual(overviewOf(did({}), empty(), null), {boxes: [], row: []});
  assert.deepEqual(boxes({decisions: {product: 0, unnamed: 3}}), []);
  assert.deepEqual(boxes({tasks: 1}), [{name: 'Work done', big: '1', unit: 'task finished', small: '', to: 'tasks'}]);
  assert.equal(boxes({tasks: 2, without_card: 2})[0].small, 'without a question to you');
  assert.deepEqual(boxes({}, 5), [{name: 'Goals', big: '5', unit: 'open', small: 'none reached in these days', to: 'goals'}]);
});

test('a goal is reached, as the hub counts it, not only closed', () => {
  assert.deepEqual(boxes({goals_reached: 1}, 2), [{name: 'Goals', big: '1', unit: 'reached', small: '2 open', to: 'goals'}]);
});

test('the space freed says its first day when the disk was measured from later on', () => {
  const unit = (since: string) => {
    const disk = diskOf();
    return overviewOf(didOf(), fieldOf(), {...disk, measured: {...disk.measured!, since}})!.boxes[2].unit;
  };
  assert.equal(unit('2026-03-16T09:00:00Z'), 'GB');
  assert.equal(unit('2026-03-20T09:00:00Z'), 'GB since 20 March');
});

test('the days counted are said, over the end of a month too', () => {
  assert.equal(daysSaid('2026-12-24', '2026-12-30'), '24 to 30 December');
  assert.equal(daysSaid('2026-12-28', '2027-01-03'), '28 December to 3 January');
  assert.equal(daysSaid('2026-12-30', '2026-12-30'), '30 December');
});

test('a hub from before gives no overview', () => {
  assert.equal(overviewOf({}, fieldOf(), diskOf()), null);
});

test('the time is rounded down, and its first day stands beside the number', () => {
  const said = (minutes: number, since?: string) => {
    const [box] = boxes({saved: {lines: [{what: 'hung', n: minutes, each: 1}], minutes, since}});
    return `${box.about} ${box.big} ${box.unit}`;
  };
  assert.deepEqual([1, 59, 60, 119, 120].map(m => said(m)), ['about 1 minute', 'about 59 minutes', 'about 1 hour', 'about 1 hour', 'about 2 hours']);
  assert.equal(said(130, '2026-12-27'), 'about 2 hours since 27 December');
});

test('"other" stands only beside counted tasks, and one has no "each"', () => {
  const facts = (lines: NonNullable<Period['saved']>['lines']) => boxes({saved: {lines, minutes: 9}})[0].how!.facts;
  assert.deepEqual(facts([{what: 'question', n: 1, each: 2}]), [['1 question settled', '2 min'], ['In all', '9 min']]);
  assert.deepEqual(facts([{what: 'task', n: 3, each: 2}, {what: 'hung', n: 2, each: 1}]), [['3 tasks without a question to you', '2 min each'], ['2 other hung commands ended', '1 min each'], ['In all', '9 min']]);
});

test('a kind a newer hub counts is said as other things, and the rows add up', () => {
  const {facts} = boxes({saved: {lines: [{what: 'task', n: 3, each: 2}, {what: 'made_up', n: 4, each: 5}], minutes: 26}})[0].how!;
  assert.deepEqual(facts, [['3 tasks without a question to you', '2 min each'], ['4 other things', '5 min each'], ['In all', '26 min']]);
});

test('rows the hub left out are counted, and answers of no listed rule are said', () => {
  const field = {...fieldOf(), left_out: {changes: 1}};
  assert.match(overviewOf(didOf(), field, null)!.boxes[2].small, /, 300 changes merged$/);
  assert.deepEqual(boxes({decisions: {product: 4, unnamed: 1}})[0].how, {title: 'At least 4', facts: [['We cannot tell what 1 more answer of yours is about.', '']]});
  assert.equal(boxes({decisions: {product: 4, unnamed: 0}})[0].how, undefined);
});
