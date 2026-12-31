import assert from 'node:assert/strict';
import {test} from 'node:test';
import {freeAgents, nextPieces, noNewAgent, restSummary, restWord, type AtRest} from '../src/atRest.ts';

const NONE = {up: 0, working: 0, blocked: 0, waits: 0, free: 0, unexplained: 0, full: 0, over: 0, leads: 0, unknown: 0};
const rest = (counts: Partial<AtRest['counts']>, more: Partial<AtRest['nobody']> = {}): AtRest => ({agents: {}, counts: {...NONE, ...counts}, nobody: {n: 5, issues: true, next: [], ...more}});

test('the line counts each agent once and leaves a 0 out', () => {
  assert.equal(restSummary(rest({up: 9, working: 3, blocked: 1, waits: 2, free: 2, full: 1})), '9 up: 3 working, 1 blocked, 2 wait with a reason, 2 free, 1 is finished (context full). 5 tasks have nobody.');
  assert.equal(restSummary(rest({up: 8, working: 1, waits: 1, free: 1, unexplained: 1, full: 1, over: 1, leads: 2}, {n: 1})), '8 up: 1 working, 1 waits with a reason, 1 free, 1 stands with no reason known, 2 are finished and 2 leads idle. 1 task has nobody.');
  assert.equal(restSummary(rest({up: 3, working: 3}, {n: 0})), '3 up: 3 working.');
  assert.equal(restSummary(rest({up: 1, leads: 1}, {n: 0})), '1 up: 1 lead idle.');
});

test('issues that were not read are said', () => {
  assert.match(restSummary(rest({up: 1, working: 1}, {issues: false})), /5 tasks have nobody \(issues not read\)\.$/);
  assert.match(restSummary(rest({up: 1, working: 1}, {unread: ['acme/shop']})), /\(issues not read\)\.$/);
});

test('a row says why its agent rests; a lead stays idle', () => {
  const at: AtRest = {...rest({}), agents: {a: {kind: 'waits', why: 'waits: your answer'}, b: {kind: 'free'}, c: {kind: 'unexplained'}, d: {kind: 'full'}, e: {kind: 'over'}, f: {kind: 'lead'}}};
  assert.deepEqual([...'abcdefg'].map(id => restWord(at, id)), ['waits: your answer', 'free', 'no reason known', 'finished: its context is full', 'finished: its work is over', undefined, undefined]);
  assert.equal(restWord(undefined, 'a'), undefined);
});

test('the free ones, longest at rest first, and what is next', () => {
  const now = Date.parse('2026-01-02T00:00:00Z');
  const since = (min: number) => ({since: new Date(now - min * 60e3).toISOString()});
  const at: AtRest = {...rest({}, {next: [{name: 'acme/shop#61', title: 'Prices', url: 'https://github.com/acme/shop/issues/61'}, {name: 'task:shop/9', title: 'x', url: 'javascript:alert(1)'}]}), agents: {'agent:h/r/a': {kind: 'free'}, 'agent:h/r/b': {kind: 'free'}, 'agent:h/r/c': {kind: 'full'}}};
  const free = freeAgents(at, {'agent:h/r/a': since(40), 'agent:h/r/b': since(305), 'agent:h/r/c': since(1)}, {'agent:h/r/b': {lead: 'agent:h/r/lead'}}, now);
  assert.deepEqual(free.map(f => [f.name, f.lead, f.rested]), [['b', 'lead', '5 h'], ['a', undefined, '40 min']]);
  assert.deepEqual(nextPieces(at).map(p => [p.name, p.url]), [['shop#61', 'https://github.com/acme/shop/issues/61'], ['shop/9', undefined]]);
});

test('the quota is named only when it stops a new agent, the room only when it is known', () => {
  assert.equal(noNewAgent(rest({}), true), undefined);
  const at = {...rest({}), no_new: {window: 'week', ends: '2026-01-02T22:00:00Z', room: 4}};
  assert.equal(noNewAgent(at, false, 'UTC'), 'No new agent now: at the pace of the last day the week\u2019s quota ends 2 January, 22:00 (the machine has room for 4).');
  assert.equal(noNewAgent({...at, no_new: {...at.no_new, lasts: true}}, false, 'UTC'), 'No new agent now: the week\u2019s quota is just enough for those at work until it resets 2 January, 22:00.');
  assert.match(noNewAgent({...at, no_new: {...at.no_new, room: undefined}}, true, 'UTC')!, /22:00\. A free one takes/);
});
