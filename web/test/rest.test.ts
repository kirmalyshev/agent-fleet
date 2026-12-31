import assert from 'node:assert/strict';
import {test} from 'node:test';
import {doorbellFacts, doorbellRows, dur, flowFacts, hostRows, hubFacts, lostRows, resourceRows, toDo} from '../src/rest.ts';
import {FLOW, rest, STATS} from './fleetFixture.ts';

test('durations read in minutes, hours and days', () => {
  assert.deepEqual([dur(null), dur(900), dur(4200), dur(190_000)], ['–', '900 ms', '4.2 s', '3m 10s']);
});

test('the resource filter reaches the holder and the queue; capacity rules are not filtered', () => {
  const {resources, limits, quotas} = resourceRows(rest(), 'very-long-name');
  assert.equal(resources.length, 1);
  assert.deepEqual([limits.length, quotas.length], [1, 0]);
  assert.equal(resourceRows(rest(), 'team').quotas.length, 1);
});

test('doorbells split into undelivered and unread', () => {
  const {undelivered, unread} = doorbellRows(rest(), '');
  assert.deepEqual([undelivered.map(m => m.key), unread.map(m => m.key)], [['m1'], ['m2']]);
  assert.equal(doorbellRows(rest(), 'sandbox').undelivered.length, 0);
});

test('the lost tells are listed and filtered by why', () => {
  assert.deepEqual(lostRows(STATS, 'no agent holds').map(t => t.key), ['l1']);
  assert.deepEqual([lostRows(STATS, 'sandbox'), lostRows(null, '')], [[], []]);
});

test('only lost doorbells are red; no stats, no facts', () => {
  assert.deepEqual(doorbellFacts(STATS).filter(f => f.standsOut).map(f => [f.label, f.standsOut]), [['lost, undelivered > 10 min', 'red']]);
  assert.deepEqual([doorbellFacts(null), hubFacts(null)], [[], []]);
  assert.equal(hubFacts(STATS)[0].value, 'Up for 1 day');
  assert.deepEqual(flowFacts('p', FLOW['storefront-checkout-and-payments-service']).filter(f => f.standsOut).map(f => f.standsOut), ['orange']);
});

test('a host stands out for a late report, load over 2 per core, and under 5 GB free', () => {
  const [studio, mini] = hostRows(rest(), STATS, '');
  assert.deepEqual([studio.isLoaded, studio.isFull, studio.isLate], [true, true, false]);
  assert.deepEqual([mini.isLoaded, mini.isFull, mini.isLate, mini.load], [false, false, true, '']);
  assert.deepEqual(hostRows(rest(), null, 'mini').map(h => h.key), ['mini']);
});

test('only a failure not ended well since is wrong now, and it says what to do', () => {
  const at = '2026-01-01T00:00:00Z';
  const last = {...STATS.log!.hosts!.studio.last!, recent: [
    {at, kind: 'ring', subject: 'w', text: 't'},
    {at, kind: 'herdr', subject: 'agent.list', text: 't', recovered_at: at},
  ]};
  const [studio] = hostRows(rest(), {log: {hosts: {studio: {last}}}}, 'studio');
  assert.deepEqual([studio.isRingWrong, studio.isHerdrWrong, studio.recent.map(e => e.kind)], [true, false, ['herdr', 'ring']]);
  // A count with no list behind it is not known to be wrong now.
  assert.equal(hostRows(rest(), STATS, 'studio')[0].isRingWrong, false);
  assert.equal(toDo(studio.recent[0]), 'Nothing to do.');
  assert.match(toDo(studio.recent[1]), /pane/);
});

test('a host on battery says its charge, and one on AC or without a battery says nothing', () => {
  const r = rest();
  const m = {cores: 1, load1: 0, load5: 0, load15: 0, memory_used: 0, memory_total: 0};
  const said = (power?: {on_battery: boolean; percent: number}) => {
    r.state.hosts.studio.machine = {...m, power};
    return hostRows(r, null, 'studio')[0].battery;
  };
  assert.deepEqual([said({on_battery: true, percent: 19}), said({on_battery: false, percent: 19}), said()], ['on battery at 19%', '', '']);
});
