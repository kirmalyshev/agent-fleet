import assert from 'node:assert/strict';
import {test} from 'node:test';
import type {Item} from '../src/inbox.ts';
import {fill, type Seat, type Slot} from '../src/panes.ts';
import {KEYS} from '../src/keys.ts';
import {nextWaiting, note, ordered, rowOf, talkKey, type Seen} from '../src/talk.ts';

const seat = (name: string, over: Partial<Seat> = {}): Seat => ({agent: `agent:studio/acme/${name}`, role: 'domain-lead', domain: null, host: 'studio', life: 'a', state: 'idle', reason: null, ...over});
const coordinator = seat('coordinator', {role: 'root-coordinator'});
const ask = (by: string): Item => ({id: `ask-${by}`, ask: {by: `agent:studio/acme/${by}`, question: 'Which plan?', since: '2026-01-01T00:00:00Z'}});
const rows = (slots: Slot[], open: Item[] = [], seen: Record<string, Seen> = {}) => slots.map(slot => rowOf(slot, open, seen));

test('the coordinator, then who needs you, unread done, working, the rest', () => {
  const slots = fill([], [seat('idle'), seat('work', {state: 'working'}), seat('menu', {state: 'blocked'}), seat('asks'), seat('new', {state: 'done'}), seat('old', {state: 'done'}), coordinator]);
  const seen = {'agent:studio/acme/new': {sig: '', at: 1, isSeen: false}};
  const all = ordered(rows(slots, [ask('asks')], seen), null);
  assert.deepEqual(all.map(row => row.name), ['Coordinator', 'asks', 'menu', 'new', 'work', 'idle', 'old']);
  assert.deepEqual(all.map(row => row.state), ['idle', 'asking', 'asking', 'done', 'working', 'idle', 'read']);
  assert.equal(all[1].second, 'Which plan?');
});

test('a held list keeps its order, and a newcomer goes last', () => {
  const slots = fill([], [coordinator, seat('a'), seat('b', {state: 'blocked'}), seat('c')]);
  const held = ['coordinator', 'agent:studio/acme/a', 'agent:studio/acme/b'];
  assert.deepEqual(ordered(rows(slots), held).map(row => row.name), ['Coordinator', 'a', 'b', 'c']);
});

test('unread is a change since it was last shown', () => {
  const idle = fill([], [coordinator, seat('a')]);
  const first = note({}, idle, [], ['coordinator'], 1000);
  assert.deepEqual(first['agent:studio/acme/a'], {sig: 'a idle ', at: null, isSeen: true});
  const done = fill(idle, [coordinator, seat('a', {state: 'done'})]);
  const changed = note(first, done, [], ['coordinator'], 2000);
  assert.deepEqual(changed['agent:studio/acme/a'], {sig: 'a done ', at: 2000, isSeen: false});
  assert.equal(note(changed, done, [], ['coordinator'], 3000)['agent:studio/acme/a'].at, 2000);
  assert.equal(note(changed, done, [], ['agent:studio/acme/a'], 3000)['agent:studio/acme/a'].isSeen, true);
  assert.equal(note(first, idle, [ask('a')], ['coordinator'], 4000)['agent:studio/acme/a'].isSeen, false);
});

test('the next one that waits, going round', () => {
  const all = rows(fill([], [coordinator, seat('a', {state: 'blocked'}), seat('b'), seat('c', {state: 'blocked'})]));
  assert.equal(nextWaiting(all, 'coordinator'), 'agent:studio/acme/a');
  assert.equal(nextWaiting(all, 'agent:studio/acme/a'), 'agent:studio/acme/c');
  assert.equal(nextWaiting(all, 'agent:studio/acme/c'), 'agent:studio/acme/a');
  assert.equal(nextWaiting(rows(fill([], [coordinator])), 'coordinator'), null);
});

test('the board takes its own chords and no other', () => {
  const press = (code: string, mods: Partial<Record<'altKey' | 'ctrlKey' | 'metaKey' | 'shiftKey', boolean>>) => ({code, altKey: false, ctrlKey: false, metaKey: false, shiftKey: false, ...mods});
  assert.deepEqual(talkKey(press('Digit3', {altKey: true}), true), {do: 'row', n: 3});
  assert.deepEqual(talkKey(press('KeyJ', {altKey: true}), false), {do: 'next'});
  assert.deepEqual(talkKey(press('KeyK', {metaKey: true}), true), {do: 'menu'});
  assert.deepEqual(talkKey(press('KeyK', {ctrlKey: true}), false), {do: 'menu'});
  assert.deepEqual(talkKey(press('KeyD', {altKey: true}), true), {do: 'split', isStacked: false});
  assert.deepEqual(talkKey(press('KeyD', {altKey: true, shiftKey: true}), false), {do: 'split', isStacked: true});
  // Ctrl+K on a Mac is the program's, as are Alt+B, AltGr and every bare key.
  for (const other of [press('KeyK', {ctrlKey: true}), press('KeyB', {altKey: true}), press('Digit2', {altKey: true, ctrlKey: true}), press('KeyJ', {}), press('KeyW', {altKey: true, shiftKey: true})]) assert.equal(talkKey(other, true), null);
});

test('every chord of Panes in the table of keys is one Panes takes', () => {
  const code = (name: string) => (/^[0-9]$/.test(name) ? `Digit${name}` : /^[a-z]$/.test(name) ? `Key${name.toUpperCase()}` : ({'/': 'Slash', '[': 'BracketLeft', ']': 'BracketRight', backquote: 'Backquote'})[name]!);
  for (const {press: [chord]} of KEYS.filter(k => k.place === 'talk')) {
    const parts = chord.split('+');
    assert.ok(talkKey({code: code(parts.at(-1)!), altKey: parts[0] === 'alt', ctrlKey: false, metaKey: false, shiftKey: parts.includes('shift')}, false), chord);
  }
});
