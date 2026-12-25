// No test is lost between CI's web jobs.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {test} from 'node:test';
import {filesOf, SHARDS, testFiles} from './shards.ts';

test('the shards run every test file on disk, each once', () => {
  assert.deepEqual(SHARDS.flatMap(filesOf).sort(), testFiles());
});

test('the workflow runs every shard', () => {
  const workflow = readFileSync(new URL('../../.github/workflows/rust.yml', import.meta.url), 'utf8');
  assert.match(workflow, /shard: \[1, 2, 3\]\n/);
  assert.match(workflow, /bun run test:shard -- \$\{\{ matrix\.shard \}\}\n/);
  assert.match(workflow, /bun run test:shard -- hub\n/);
  assert.match(workflow, /bun run test:shard -- webkit\n/);
});
