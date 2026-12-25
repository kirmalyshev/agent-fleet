// No test is lost between CI's web jobs.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {test} from 'node:test';
import {filesOf, SHARDS, testFiles, WEBKIT, WEBKIT_TOO} from './shards.ts';

test('the shards run every test file on disk, each once', () => {
  assert.deepEqual([...SHARDS.filter(shard => shard !== 'webkit').flatMap(filesOf), ...WEBKIT].sort(), testFiles());
});

test("WebKit's job runs its own file, and again the ones Safari must do too", () => {
  assert.deepEqual(filesOf('webkit'), [...WEBKIT, ...WEBKIT_TOO]);
  for (const name of WEBKIT_TOO) {
    // Else the job would run it in Chromium once more.
    const source = readFileSync(new URL(name, import.meta.url), 'utf8');
    // Or through the harness, which launches it.
    const launcher = /from '\.\/harness\.ts'/.test(source) ? readFileSync(new URL('harness.ts', import.meta.url), 'utf8') : source;
    assert.match(launcher, /await engine\.launch\(\)/, name);
  }
});

test('the workflow runs every shard', () => {
  const workflow = readFileSync(new URL('../../.github/workflows/rust.yml', import.meta.url), 'utf8');
  assert.match(workflow, /shard: \[1, 2, 3\]\n/);
  assert.match(workflow, /bun run test:shard -- \$\{\{ matrix\.shard \}\}\n/);
  assert.match(workflow, /bun run test:shard -- hub\n/);
  assert.match(workflow, /bun run test:shard -- webkit\n/);
});
