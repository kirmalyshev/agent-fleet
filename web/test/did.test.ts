import assert from 'node:assert/strict';
import {test} from 'node:test';
import {didOf, minutes, type Did} from '../src/did.ts';
import {didOfDays} from './didFixture.ts';

const pr = (n: number, repo: string, merged: string | null, ready_min: number | null, sent_back = false) =>
  ({repo, pr: n, merged, ready_min, reviewed: '2026-03-20', sent_back});
const did: Did = {
  today: '2026-03-22',
  since: {merges: '2026-03-01', waiting: '2026-03-01'},
  prs: [pr(1, 'o/app', '2026-03-22', 10), pr(2, 'o/app', '2026-03-01', 30, true), pr(3, 'o/web', '2026-03-21', null), pr(4, 'o/web', null, null)],
  questions: [
    {day: '2026-03-22', lead: 'agent:h/s/app-lead', n: 3}, {day: '2026-03-01', lead: 'agent:other/s/app-lead', n: 2},
    {day: '2026-03-22', lead: null, n: 4},
  ],
  waits: [
    {day: '2026-03-22', on: 'operator', lead: true, seconds: 3600}, {day: '2026-03-22', on: 'operator', lead: false, seconds: 3600},
    {day: '2026-03-22', on: 'unknown', lead: false, seconds: 7200}, {day: '2026-03-22', on: 'unknown', lead: true, seconds: 360_000},
    {day: '2026-03-01', on: 'ci', lead: false, seconds: 3600},
  ],
};

test('a period counts its own days, and a lead is its name', () => {
  const week = didOf(did, '7');
  assert.deepEqual([week.merged, week.toLeads, week.toYou, week.reviewed, week.sentBack, week.p50], [2, 3, 4, 4, 1, 10]);
  assert.deepEqual(week.leads, [{name: 'app-lead', n: 3}]);
  assert.deepEqual(week.columns.map(c => c.total), [0, 0, 0, 0, 0, 1, 1]);
  const all = didOf(did, 'all');
  assert.deepEqual([all.merged, all.toLeads, all.columns.length, all.p50, all.p90], [3, 5, 22, 30, 30]);
  assert.deepEqual(all.repos, [{name: 'app', n: 2}, {name: 'web', n: 1}]);
});

test('the questions the hub put under Others are one row with the small ones, and last', () => {
  const asked = (lead: string, n: number) => ({day: '2026-03-22', lead, n});
  const questions = [...'abcdefg'].map((name, i) => asked(`agent:h/s/${name}`, 10 - i)).concat(asked('Others', 50));
  assert.deepEqual(didOf({...did, questions}, 'all').leads.map(l => [l.name, l.n]), [['a', 10], ['b', 9], ['c', 8], ['d', 7], ['e', 6], ['Others', 59]]);
  assert.deepEqual(didOf({...did, questions: [asked('Others', 2)]}, 'all').leads, [{name: 'Others', n: 2}]);
});

test('the hours are of everyone, the unexplained ones not of a lead, and none from an older hub', () => {
  assert.deepEqual(didOf(did, 'all').waiting, {you: 2, lead: 0, ci: 1, unknown: 2});
  assert.equal(didOf({...did, since: {merges: '2026-03-01'}, waits: undefined}, 'all').waiting, null);
});

test('past sixty days the columns are weeks, and every merge is in one', () => {
  const all = didOf(didOfDays(90), 'all');
  assert.ok(all.columns[0].weekly && all.columns.length <= 14);
  assert.equal(all.columns.reduce((n, c) => n + c.total, 0), all.merged);
  assert.deepEqual([48, 360].map(minutes), ['48 min', '6 h']);
});

test("the operator's questions are those answered and taken back, and this week is set against the one before", () => {
  const all = didOf(didOfDays(90), '7').answers!;
  assert.deepEqual([all.answered, all.back, all.open, all.week, all.before], [21, 3, 2, 3, 2]);
  assert.equal(didOf({...did, answers: undefined}, 'all').answers, null);
});
