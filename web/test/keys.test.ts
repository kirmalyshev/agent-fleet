import assert from 'node:assert/strict';
import {test} from 'node:test';
import {TABS} from '../src/address.ts';
import {KEYS, named, read, type Focus, type Press, type Waiting} from '../src/keys.ts';

const press = (key: string, more: Partial<Press> = {}): Press => ({
  key,
  code: /^[a-z]$/i.test(key) ? `Key${key.toUpperCase()}` : '',
  ctrlKey: false,
  metaKey: false,
  altKey: false,
  shiftKey: false,
  repeat: false,
  isComposing: false,
  ...more,
});
const does = (p: Press, focus: Focus = 'page', waiting: Waiting = null, isMac = false) => read(p, focus, waiting, 0, isMac).does;

test('no two entries of one place share a key, and none begins another', () => {
  const ways = (k: (typeof KEYS)[number]) => [k.press, ...(k.or ? [[k.or]] : [])];
  for (const one of KEYS) {
    for (const other of KEYS) {
      if (one === other || (one.place !== other.place && one.place !== 'anywhere' && other.place !== 'anywhere')) continue;
      for (const a of ways(one)) {
        for (const b of ways(other)) assert.ok(!a.every((key, i) => b[i] === key), `${one.label} (${a}) and ${other.label} (${b})`);
      }
    }
  }
});

test('every tab has its own G key', () => {
  const to = KEYS.flatMap(k => (k.does?.kind === 'go' ? [k.does.tab] : []));
  assert.deepEqual(to.sort(), TABS.filter(t => t !== 'more').sort());
});

test('G then a letter goes to the tab, within the wait only', () => {
  const g = read(press('g'), 'page', null, 0, false);
  assert.equal(g.does, null);
  assert.deepEqual(read(press('i'), 'page', g.waiting, 100, false).does, {kind: 'go', tab: 'inbox'});
  assert.equal(read(press('i'), 'page', g.waiting, 5000, false).does, null);
  assert.equal(does(press('i')), null);
});

test('by the letter typed, and with no Latin letters by the key’s place', () => {
  assert.equal(named({key: 'k', code: 'KeyV'}), 'k');
  assert.equal(named({key: 'п', code: 'KeyG'}), 'g');
  assert.equal(named({key: '.', code: 'Slash'}), '/');
  assert.equal(named({key: ',', code: 'Slash'}), '?');
  assert.equal(named({key: '.', code: 'Period'}), '.');
  assert.deepEqual(does(press('л', {code: 'KeyK', ctrlKey: true})), {kind: 'menu'});
});

test('in a field and a dialog only Cmd/Ctrl+K is taken, in a terminal only the way out', () => {
  const k = press('k', {ctrlKey: true});
  for (const focus of ['field', 'dialog'] as const) {
    assert.deepEqual(does(k, focus), {kind: 'menu'});
    for (const key of ['g', '/', '?']) assert.equal(read(press(key), focus, null, 0, false).isTaken, false, `${focus} ${key}`);
  }
  for (const p of [k, press('g'), press('?'), press('Escape')]) assert.equal(read(p, 'terminal', null, 0, false).isTaken, false, p.key);
  assert.deepEqual(does(press('>', {code: 'Period', ctrlKey: true, shiftKey: true}), 'terminal'), {kind: 'leave'});
});

test('Cmd on a Mac, Ctrl elsewhere, and nothing else with a modifier', () => {
  assert.deepEqual(does(press('k', {metaKey: true}), 'page', null, true), {kind: 'menu'});
  assert.equal(does(press('k', {ctrlKey: true}), 'field', null, true), null);
  for (const more of [{ctrlKey: true}, {metaKey: true}, {altKey: true}]) assert.equal(read(press('/', more), 'page', null, 0, false).isTaken, false);
  assert.equal(does(press('G', {shiftKey: true})), null);
});

test('a held key does nothing twice, and Escape ends a waiting G first', () => {
  assert.equal(does(press('?', {repeat: true})), null);
  assert.equal(does(press('k', {ctrlKey: true, repeat: true})), null);
  const {waiting} = read(press('g'), 'page', null, 0, false);
  assert.equal(does(press('Escape'), 'page', waiting), null);
  assert.deepEqual(does(press('Escape'), 'field'), {kind: 'escape'});
  assert.equal(does(press('Escape'), 'dialog'), null);
});

test('J and K, or the arrows, move; Enter opens', () => {
  for (const key of ['j', 'ArrowDown']) assert.deepEqual(does(press(key)), {kind: 'move', step: 1}, key);
  for (const key of ['k', 'ArrowUp']) assert.deepEqual(does(press(key)), {kind: 'move', step: -1}, key);
  assert.deepEqual(does(press('Enter')), {kind: 'open'});
  for (const key of ['j', 'ArrowDown', 'Enter']) assert.equal(read(press(key), 'field', null, 0, false).isTaken, false, key);
});

test('held, J, K and the arrows go on moving; nothing else repeats', () => {
  for (const key of ['j', 'k', 'ArrowDown', 'ArrowUp']) assert.equal(does(press(key, {repeat: true}))?.kind, 'move', key);
  for (const key of ['g', '/', '?', 'Enter']) assert.equal(does(press(key, {repeat: true})), null, key);
  assert.equal(read(press('g', {repeat: true}), 'page', null, 0, false).waiting, null);
});
