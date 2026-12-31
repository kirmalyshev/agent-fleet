import assert from 'node:assert/strict';
import {test} from 'node:test';
import type {Board} from '../src/board.ts';
import {boardWaits, fleetAlarm, codeParts, FINDING_PLAIN, findingParts, findingPlain, findingsSummary, groupFindings, home, matches, reportAddress, waitsFor} from '../src/findings.ts';

const finding = (kind: string, subject = 'x', detail = '') => ({kind, subject, detail});

test('a finding says who handles it, and only a person’s job is red', () => {
  assert.equal(findingPlain('stale').who, "the agent's lead");
  assert.ok(findingPlain('bug').you && findingPlain('rotate').you);
  assert.ok(!findingPlain('host').you && !findingPlain('duplicate').you);
  for (const kind of ['never-heard-of-it', 'constructor']) {
    assert.deepEqual(findingPlain(kind), {who: null, next: 'No rule for this kind yet; see the detail.', you: false});
  }
});

test('the coordinator’s seat and a profile’s seat are explained apart', () => {
  const file = findingPlain('coordinator-seat');
  assert.match(file.next, /where the coordinator sits/);
  assert.equal(file.you, true);
  assert.notEqual(file.next, findingPlain('seat').next);
  assert.match(findingPlain('away').next, /the detail says/);
});

test('the words’ backticks mark code', () => {
  assert.deepEqual(codeParts('run `dev clean` now'), ['run ', 'dev clean', ' now']);
});

test('a home directory reads as ~/', () => {
  assert.equal(home('mini:/home/someone/src/a+/Users/other/b'), 'mini:~/src/a+~/b');
});

test('the filter matches kind, subject and detail, in any case', () => {
  assert.ok(matches('  SHOP ', 'stale', '/src/shop', ''));
  assert.ok(matches('', 'stale'));
  assert.ok(!matches('cart', 'stale', '/src/shop', ''));
});

test('what a person must act on is apart, the rest is by kind in the given order', () => {
  const {you, kinds} = groupFindings([finding('hung', 'a'), finding('rotate'), finding('stale'), finding('hung', 'b')]);
  assert.deepEqual(you.map(f => f.kind), ['rotate']);
  assert.deepEqual(kinds.map(([kind, rows]) => [kind, rows.map(f => f.subject)]), [['hung', ['a', 'b']], ['stale', ['x']]]);
});

test('the line under the title', () => {
  assert.equal(findingsSummary([]), 'No findings.');
  assert.equal(findingsSummary([finding('stale')]), 'No finding needs you. The fleet handles the one itself.');
  assert.equal(findingsSummary([finding('stale'), finding('hung')]), 'No finding needs you. The fleet handles all 2 itself.');
  assert.equal(findingsSummary([finding('bug')]), 'One finding needs you.');
  assert.equal(findingsSummary([finding('bug'), finding('rotate'), finding('hung')]), '2 findings need you. The fleet handles the other 1 itself.');
});

const board: Board = {
  state: {
    agents: {a1: {}, lead: {}},
    roles: {boss: {level: 'lead'}},
    episodes: {
      a1: {program: {cause: 'question', since: '2026-01-01T00:00:00Z', detail: 'y/n?'}},
      gone: {program: {cause: 'question', detail: 'from a retired agent'}},
    },
    asks: {
      carded: {by: 'lead', question: 'on a card'},
      loose: {by: 'boss', question: 'no card'},
      between: {by: 'impl', question: 'another’s', addressee: 'lead'},
      theirs: {by: 'impl', question: 'another’s too'},
    },
    tasks: {},
    worktrees: {},
    resources: {},
    mail: {},
    hosts: {},
  },
  findings: [finding('duplicate'), finding('rotate', 'c1'), finding('bug', 'c2'), finding('rotate', 'c3'), finding('bug', 'c4')],
  inbox: [{id: 'carded', ask: {by: 'lead', question: 'on a card', since: '2026-01-01T00:00:00Z'}}],
};

test('the Inbox has no waiting bars, and an ask with its card is no second one', () => {
  assert.deepEqual(boardWaits(board, 'inbox'), []);
  for (const tab of ['agents', 'findings']) assert.deepEqual(boardWaits(board, tab).map(w => w.text), ['no card', 'y/n?']);
});

test('the alarm is one line on what only the person can handle, on every tab but Findings (#2881)', () => {
  const found = {found: 'agent-fleet found a bug in itself.', then: 'Only you can report it.', to: '#findings/bug%20x'};
  assert.deepEqual(fleetAlarm([finding('rotate-refused'), finding('bug')], 'inbox'), found);
  assert.deepEqual(fleetAlarm([finding('battery')], 'agents'), {found: 'One finding needs you:', then: 'A machine runs on its battery at 20% or less.', to: '#findings/battery%20x'});
  assert.deepEqual(fleetAlarm([finding('tick')], 'agents')!.then, 'No scheduler completes coordinator tick on the coordinator\'s host, so red or conflicting PRs wake nobody.');
  assert.deepEqual(fleetAlarm(board.findings, 'inbox'), {found: '4 things only you can fix', then: '', to: '#findings'});
  assert.equal(fleetAlarm([finding('duplicate')], 'inbox'), null);
  assert.equal(fleetAlarm(board.findings, 'findings'), null);
});

test('an implementer’s ask waits for its lead when up, else the root', () => {
  const state = {
    ...board.state,
    agents: {'agent:h/r/lead': {}, 'agent:h/r/root': {}},
    roles: {
      'agent:h/r/impl': {level: 'implementer', lead: 'agent:h/r/lead'},
      'agent:h/r/orphan': {level: 'implementer', lead: 'agent:h/r/down'},
      'agent:h/r/lead': {level: 'implementation-lead'},
      'agent:h/r/root': {level: 'root-coordinator'},
    },
  };
  assert.equal(waitsFor(state, 'agent:h/r/impl'), 'lead');
  assert.equal(waitsFor(state, 'agent:h/r/orphan'), 'root');
  assert.equal(waitsFor(state, 'agent:h/r/lead'), 'you');
  assert.equal(waitsFor(state, 'host:h'), 'you');
  assert.equal(waitsFor({...state, agents: {}}, 'agent:h/r/impl'), 'the coordinator');
});

test('the public report of a bug takes no word from its detail (#2881)', () => {
  const orphan = 'fleet bug: marked to live agent agent:bigbox/shop/cart-lead yet proved an orphan — pid 42 quarterly merger notes';
  for (const [detail, words] of [
    [orphan, 'a process marked to a live agent was proved an orphan'],
    ['secretshop is in an impossible state, see bigbox', 'a bug agent-fleet caught in itself'],
  ]) {
    const url = new URL(reportAddress(detail!));
    assert.equal(url.origin + url.pathname, 'https://github.com/kirmalyshev/agent-fleet/issues/new');
    assert.equal(url.searchParams.get('body'), `agent-fleet reports: ${words}.\n\nAdd what you may share: the finding stands on your board under Findings.`);
    for (const word of ['cart', 'bigbox', '42', 'quarterly', 'merger', 'secretshop', 'impossible state']) assert.ok(!url.href.includes(word) && !decodeURIComponent(url.href).includes(word), word);
  }
});

// C13: one line first, and the rest behind "Details"; no sentence goes.
test('the line and what Details opens hold every sentence of a kind’s words', () => {
  for (const [kind, [who, next]] of Object.entries(FINDING_PLAIN)) {
    const {line, rest} = findingParts(kind);
    const first = who ? line.slice(0, -` Handled by ${who}.`.length) : line;
    assert.equal([first, rest].filter(Boolean).join(' '), next, kind);
  }
});
