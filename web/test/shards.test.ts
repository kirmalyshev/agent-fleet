// No test is lost between CI's web jobs.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {test} from 'node:test';
import {declared, filesOf, short, SHARDS, testFiles, WEBKIT, WEBKIT_SECONDS, WEBKIT_TOO} from './shards.ts';

test('the shards run every test file on disk, each once', () => {
  assert.deepEqual([...SHARDS.filter(shard => shard !== 'webkit').flatMap(filesOf), ...WEBKIT].sort(), testFiles());
});

test("WebKit's job runs its own file, and again the ones Safari must do too", () => {
  assert.deepEqual(filesOf('webkit'), [...WEBKIT, ...WEBKIT_TOO]);
  for (const name of WEBKIT_TOO) {
    // Else the job would run it in Chromium once more.
    const source = readFileSync(new URL(name, import.meta.url), 'utf8');
    // Or through the harness, which launches it.
    const launcher = /from '\.\/(harness|goalsHub)\.ts'/.test(source) ? readFileSync(new URL('harness.ts', import.meta.url), 'utf8') : source;
    assert.match(launcher, /await engine\.launch\(\)/, name);
  }
});

test("WebKit's times name only files its job runs", () => {
  assert.deepEqual(Object.keys(WEBKIT_SECONDS).filter(name => !filesOf('webkit').includes(name)), []);
});

test('the workflow runs every shard', () => {
  const workflow = readFileSync(new URL('../../.github/workflows/rust.yml', import.meta.url), 'utf8');
  assert.match(workflow, /shard: \[1, 2, 3\]\n/);
  assert.match(workflow, /bun run test:shard -- \$\{\{ matrix\.shard \}\}\n/);
  assert.match(workflow, /bun run test:shard -- hub\n/);
  assert.match(workflow, /bun run test:shard -- webkit\n/);
});

const source = (name: string) => readFileSync(new URL(name, import.meta.url), 'utf8');

test('bunfig.toml lists exactly the files whose suites ask for concurrency', () => {
  const asks = (name: string) => /^\s*(suite|describe|test)\(.*\bconcurrency:/m.test(source(name));
  // A file's own suites, and those of a module of this folder that it imports.
  const wanted = testFiles().filter(name => asks(name) || [...source(name).matchAll(/from '\.\/([^']+)'|import '\.\/([^']+)'/g)].some(m => asks(m[1] ?? m[2]!)));
  const listed = [...readFileSync(new URL('../bunfig.toml', import.meta.url), 'utf8').matchAll(/"\*\*\/test\/([^"*]+)"/g)].map(m => m[1]!);
  assert.deepEqual(listed.sort(), wanted);
});

test('a file that did not run in full is named', () => {
  const report = '<testsuite name="test/a.test.ts" file="test/a.test.ts" tests="2" assertions="0">';
  const two = "test('one', f);\n  test('two', f);\n";
  assert.deepEqual(short(report, ['a.test.ts'], () => two), []);
  assert.deepEqual(short(report, ['a.test.ts'], () => two + two), ['test/a.test.ts: ran 2 tests, declares 4']);
  assert.deepEqual(short(report, ['b.test.ts'], () => ''), ['test/b.test.ts: ran 0 tests, declares 1']);
  assert.equal(declared("/x/.test(a); latest('no');"), 0);
});

// Bun leaves `t.test` subtests out of its counts, so the check above would not see one vanish.
test('no test file uses a subtest', () => {
  assert.deepEqual(testFiles().filter(name => /\bt\.test\(['`]/.test(source(name))), []);
});
