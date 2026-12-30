import assert from 'node:assert/strict';
import {test} from 'node:test';
import {allowed, answerStore, folded, MOVES, pressId, type Answer, type Press, type Reply, type Undone} from '../src/answers.ts';
import type {Item} from '../src/inbox.ts';

const PRESS: Press = {ask: 'q', press: 'p1', answer: 'No', approve: false};
const HELD: Reply = {kind: 'held', held: 'h1', until: '2026-01-01T00:00:10Z'};
const item = (extra: Partial<Item> = {}): Item => ({id: 'q', ask: {by: 'a', question: 'q?', since: '2026-01-01T00:00:00Z'}, ...extra});
const settle = () => new Promise(done => setImmediate(done));

function store(reply: Reply | Error = HELD, undone: Undone | Error = {kind: 'undone'}, kept?: Record<string, Answer>) {
  const posted: Press[] = [];
  let saved: Record<string, Answer> = {};
  const made = answerStore({
    post: async press => {
      posted.push(press);
      if (reply instanceof Error) throw reply;
      return reply;
    },
    undo: async () => {
      if (undone instanceof Error) throw undone;
      return undone;
    },
    keep: all => void (saved = {...all}),
    kept,
  });
  return {made, posted, saved: () => saved};
}
const phase = (made: ReturnType<typeof store>['made']) => made.get().q?.phase;

test('a press is posted at once, and a second while it is on the way does nothing', async () => {
  const {made, posted} = store();
  assert.ok(made.press(PRESS));
  assert.equal(posted.length, 1);
  assert.ok(!made.press({...PRESS, answer: 'Yes'}));
  await settle();
  assert.equal(phase(made), 'saved');
  assert.ok(!made.press(PRESS));
  assert.equal(posted.length, 1);
});

test('Undo withdraws a saved answer, and the card opens although the board still says pending', async () => {
  const {made} = store();
  made.press(PRESS);
  await settle();
  made.undo('q', made.get().q);
  await settle();
  assert.equal(phase(made), 'withdrawn');
  const pending = {answer: 'No', approve: false, held: 'h1', until: HELD.kind === 'held' ? HELD.until : ''};
  assert.equal(folded(item({pending}), made.get().q), null);
  made.seen([item({pending})], 0);
  assert.equal(phase(made), 'withdrawn', 'a poll begun before the Undo still shows it');
  made.seen([item()], Infinity);
  assert.equal(phase(made), undefined);
});

test('a late Undo says so', async () => {
  const {made} = store(HELD, {kind: 'late', answer: 'No'});
  made.press(PRESS);
  await settle();
  made.undo('q', made.get().q);
  await settle();
  assert.equal(phase(made), 'late');
});

test('after a reload Undo works from the board alone, and one that cannot reach the hub keeps the answer', async () => {
  const {made} = store(HELD, new Error('The hub is unreachable.'));
  made.undo('q', {answer: 'No', approve: false, held: 'h1', until: '2026-01-01T00:00:10Z'});
  await settle();
  assert.equal(phase(made), 'saved');
  assert.equal(made.get().q.error, 'The hub is unreachable.');
});

test('after a failed Undo the board still has the last word', async () => {
  const pending = {answer: 'No', approve: false, held: 'h1', until: '2026-01-01T00:00:10Z'};
  // Sent after all, or taken back with the reply lost: each with and without the board ever showing it pending.
  for (const last of [item({answer: {answer: 'No'}}), item()]) {
    for (const wasShown of [true, false]) {
      const {made} = store(HELD, new Error('The hub is unreachable.'));
      made.press(PRESS);
      await settle();
      made.undo('q', made.get().q);
      await settle();
      made.seen([item()], 0);
      assert.equal(phase(made), 'saved', 'a poll begun before the press says nothing');
      if (wasShown) made.seen([item({pending})], Infinity);
      assert.equal(made.get().q.error, 'The hub is unreachable.', 'said while it is pending');
      made.seen([last], Infinity);
      assert.equal(phase(made), undefined);
    }
  }
});

test('a press that cannot reach the hub keeps the choice across a reload, and retries as itself', async () => {
  const first = store(new Error('The hub is unreachable.'));
  first.made.press(PRESS);
  await settle();
  assert.equal(phase(first.made), 'failed');
  const second = store(HELD, undefined, first.saved());
  assert.equal(second.made.get().q.answer, 'No');
  assert.ok(second.made.press(second.made.get().q));
  assert.equal(second.posted[0].press, 'p1');
});

test('a page closed before the hub confirmed reads as not saved, until the board shows it arrived', () => {
  const {made} = store(HELD, undefined, {q: {...PRESS, phase: 'saving', attempt: 1}});
  assert.equal(phase(made), 'failed');
  made.seen([item({pending: {answer: 'No', approve: false, held: 'h1', until: '2026-01-01T00:00:10Z'}})], 0);
  assert.equal(phase(made), undefined);
});

test("a second device sees the first one's answer", async () => {
  const {made} = store({kind: 'other', pending: {answer: 'Yes', held: 'h0', until: '2026-01-01T00:00:10Z'}});
  made.press(PRESS);
  await settle();
  assert.equal(made.get().q.answer, 'Yes');
  assert.equal(made.get().q.isOthers, true);
});

test('an answer given elsewhere keeps whether it approves, also in the same words (#2898)', async () => {
  for (const approve of [true, false]) {
    const {made} = store({kind: 'other', pending: {answer: 'ok', approve, held: 'h0', until: '2026-01-01T00:00:10Z'}});
    made.press({...PRESS, answer: 'ok', approve: !approve});
    await settle();
    assert.deepEqual([made.get().q.approve, made.get().q.isOthers], [approve, true]);
  }
});

test('an approval that failed is not cleared by the same words that approve nothing (#2898)', () => {
  const {made} = store(HELD, undefined, {q: {...PRESS, approve: true, phase: 'failed', attempt: 1}});
  made.seen([item({answer: {answer: 'No', approve: false}})], Infinity);
  assert.equal(phase(made), 'failed');
  made.seen([item({answer: {answer: 'No', approve: true}})], Infinity);
  assert.equal(phase(made), undefined);
});

test('a hub without holding sends at once, and the card waits for the board to show it', async () => {
  const {made} = store({kind: 'sent'});
  made.press({...PRESS, replaces: 'Yes'});
  await settle();
  made.seen([item({answer: {answer: 'Yes'}})], 0);
  assert.equal(phase(made), 'sent', 'a poll begun before the press is not the news');
  made.seen([item({answer: {answer: 'No'}})], Infinity);
  assert.equal(phase(made), undefined);
});

test('signing out forgets the page, and the late word of its press changes nothing', async () => {
  const {made} = store();
  made.press(PRESS);
  made.clear();
  await settle();
  assert.deepEqual(made.get(), {});
});

test('the table refuses what it does not list', () => {
  for (const [move, {from}] of Object.entries(MOVES)) {
    for (const was of [null, 'saving', 'saved', 'sent', 'failed', 'withdrawing', 'withdrawn', 'late'] as const) {
      assert.equal(allowed(move as keyof typeof MOVES, was), from.includes(was));
    }
  }
  assert.ok(!allowed('undo', 'saving') && !allowed('held', 'withdrawn'));
});

test('a press id fits the hub and is new each time', () => {
  assert.ok(pressId().length <= 64 && pressId() !== pressId());
});
