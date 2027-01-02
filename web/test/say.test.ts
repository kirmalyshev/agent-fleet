import assert from 'node:assert/strict';
import {test} from 'node:test';
import {goesTo, heard, said, talkPath, thread, wentTo, type Saying} from '../src/say.ts';

const ids = () => { let n = 0; return () => `p${++n}`; };
const OWNER = 'agent:h/recipes/writer';
const LEAD = 'agent:h/recipes/lead';

test('a failed message sent again is the same press, other words are a new one', () => {
  const id = ids();
  const first = said({at: 'idle'}, 'go on', OWNER, id)!;
  assert.equal(said(first, 'go on', OWNER, id), null, 'one at a time');
  assert.equal(said({at: 'idle'}, '', OWNER, id), null);
  const failed = heard(first, first.press, {ok: false, error: 'no'});
  assert.equal(said(failed, 'go on', LEAD, id)!.press, first.press);
  assert.notEqual(said(failed, 'stop', OWNER, id)!.press, first.press);
});

test('an answer on another press changes nothing', () => {
  const sending: Saying = {at: 'sending', press: 'p2', text: 'x', shown: OWNER};
  assert.equal(heard(sending, 'p1', {ok: true, to: {agent: OWNER, as: 'owner'}}), sending);
  assert.equal(heard({at: 'idle'}, 'p1', {ok: false, error: 'no'}).at, 'idle');
});

test('the line says who gets it and where an answer comes, and who got it when that changed', () => {
  assert.match(goesTo({agent: OWNER, as: 'owner'}), /writer, who has this task\..*card, or in its pane/);
  assert.match(goesTo({agent: LEAD, as: 'lead'}), /lead, the lead/);
  assert.match(goesTo({agent: LEAD, as: 'coordinator'}), /coordinator\. .*report in the Inbox/);
  assert.ok(goesTo(null));
  assert.equal(wentTo({agent: OWNER, as: 'owner'}, OWNER), 'Sent to writer.');
  assert.equal(wentTo({agent: LEAD, as: 'lead'}, OWNER), 'Sent to lead, as writer no longer has it or is not up.');
  assert.equal(talkPath({task: 'task:a/b#1'}), '/board/say?task=task%3Aa%2Fb%231');
});

test('a goal\'s talk is both sides by time, and says where the answer comes', () => {
  const you = {id: 'm', text: 'how far?', to: LEAD, since: '2026-01-01T10:00:00Z'};
  const lead = (id: string, at: string) => ({id, by: LEAD, text: id, at});
  const all = thread({to: null, questions: [], said: [you], answers: [lead('a', '2026-01-01T09:00:00Z'), lead('b', '2026-01-01T11:00:00Z')]});
  assert.deepEqual(all.map(m => ('you' in m ? m.you.id : m.lead.id)), ['a', 'm', 'b']);
  const about = {goal: 'goal:x'};
  assert.match(goesTo({agent: LEAD, as: 'lead'}, about), /lead, the lead\. Its answer comes here/);
  assert.match(goesTo({agent: LEAD, as: 'coordinator'}, about), /nobody else leads this goal.*Inbox/);
  assert.equal(talkPath(about), '/board/say?goal=goal%3Ax');
});
