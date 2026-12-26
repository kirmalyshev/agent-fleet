import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {test} from 'node:test';

const built = (file: string) => readFileSync(new URL(`../../src/${file}`, import.meta.url), 'utf8');

// The late part is a build of its own (vite.config.ts): what it takes from the page it reads off
// `agentFleetPage`, so a second copy of React or of a store is never in it.
test('the late file takes from the page what the page gives, and has no React of its own', () => {
  const page = built('board-next.html');
  const late = built('board-late.js');
  assert.equal(page.split('globalThis.agentFleetPage=').length, 2);
  const given = page.slice(page.indexOf('globalThis.agentFleetPage='));
  const places = given.slice(given.indexOf('[') + 1, given.indexOf(']')).split(',').length;
  const read = Array.from(late.matchAll(/agentFleetPage\[(\d+)\]/g), ([, at]) => Number(at));
  assert.ok(read.length, 'the late file reads nothing of the page');
  // Each place the page gives is read once, and nothing past them.
  assert.deepEqual([...new Set(read)].sort((a, b) => a - b), Array.from({length: places}, (_, at) => at));
  // A string React keeps through minifying.
  const react = '__CLIENT_INTERNALS_DO_NOT_USE_OR_WARN_USERS_THEY_CANNOT_UPGRADE';
  assert.ok(page.includes(react));
  assert.ok(!late.includes(react), 'React is in the late file too');
  // The fonts are files the hub serves (#2293): none comes in with a part loaded later.
  assert.doesNotMatch(late, /@font-face|font\/woff|wOF2|d09GMg/);
});
