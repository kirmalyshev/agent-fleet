import assert from 'node:assert/strict';
import {test} from 'node:test';
import {tabCounts} from '../src/board.ts';
import {brief, headed, matches, route} from '../src/goalsView.ts';
import {BOARD} from './fixture.ts';
import {withGoals} from './goalsFixture.ts';

test('the address says which page: by project, by lead, one goal', () => {
  assert.deepEqual(route(null), {page: 'projects'});
  assert.deepEqual(route('leads'), {page: 'leads'});
  assert.deepEqual(route('goal:fast-pages'), {page: 'goal', id: 'goal:fast-pages'});
  assert.deepEqual(route('something-else'), {page: 'projects'});
});

test('a time in its largest unit', () => {
  const now = Date.parse('2026-01-10T00:00:00Z');
  const at = (ms: number) => new Date(now - ms).toISOString();
  assert.equal(brief(at(25 * 60_000), now), '25m');
  assert.equal(brief(at(5 * 3_600_000), now), '5h');
  assert.equal(brief(at(2 * 86_400_000), now), '2d');
  assert.equal(brief(at(-60_000), now), '0m');
});

test('a long goal is headed by its first sentence, a short one is whole', () => {
  assert.deepEqual(headed('Returns work.'), {head: 'Returns work.', rest: ''});
  const long = `Every price is the price paid in the end: ${'tax and delivery are in it from the start '.repeat(4)}`;
  assert.equal(headed(long).head, 'Every price is the price paid in the end.');
  assert.match(headed(long).rest, /^Tax and delivery/);
});

test('the filter looks at every word given to it', () => {
  assert.ok(matches(' SEARCH ', 'A goal', 'search'));
  assert.ok(matches('', undefined));
  assert.ok(!matches('cart', 'A goal', undefined));
});

test('a hub that sends goals counts them beside the tab; one that sends none has no number', () => {
  assert.equal(tabCounts(withGoals()).goals, 12);
  assert.equal('goals' in tabCounts(BOARD), false);
});

// By lead draws the hub's groups and nothing else: a goal in none of them would not be seen there.
test('every goal of the fixture is in one group of By lead', () => {
  const {rows, byLead} = withGoals().goals!;
  assert.deepEqual(byLead.flatMap(g => g.goals).sort(), rows.map(r => r.id).sort());
});
