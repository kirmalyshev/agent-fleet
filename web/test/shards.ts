// Which test files each web job of CI runs: `bun test/shards.ts <1|2|3|hub|webkit>`, and `all` for
// `bun run test`.
import {spawnSync} from 'node:child_process';
import {mkdtempSync, readdirSync, readFileSync, rmSync} from 'node:fs';
import {availableParallelism, tmpdir} from 'node:os';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';

export const SHARDS = ['1', '2', '3', 'hub', 'webkit'] as const;
export type Shard = (typeof SHARDS)[number];

/** Needs the built hub, so the `host-install` job runs it. */
export const HUB = ['panes.tmux.browser.test.ts'];
/** Needs WebKit, which only its own job installs. */
export const WEBKIT = ['startNew.webkit.browser.test.ts'];
/** What Safari must do too: these run in Chromium with the others, and once more in WebKit's job. */
export const WEBKIT_TOO = ['command.browser.test.ts', 'goals.browser.test.ts', 'goalsPresses.browser.test.ts', 'options.browser.test.ts', 'overflow.browser.test.ts', 'phoneInbox.browser.test.ts'];
/**
 * The second and third machines', balanced by time. The first takes every file named in no list,
 * so a new one runs.
 */
export const SECOND = ['addresses.browser.test.ts', 'browser.test.ts', 'composer.browser.test.ts', 'growing.browser.test.ts', 'kanban.browser.test.ts', 'oldAddresses.browser.test.ts', 'rest.browser.test.ts', 'wait.browser.test.ts'];
export const THIRD = ['command.browser.test.ts', 'inbox.browser.test.ts', 'keys.browser.test.ts', 'oldAddressesMore.browser.test.ts', 'paneSocket.browser.test.ts', 'step4.browser.test.ts', 'options.browser.test.ts', 'setup.browser.test.ts', 'tree.browser.test.ts'];

const here = fileURLToPath(new URL('.', import.meta.url));
export const testFiles = () => readdirSync(here).filter(name => name.endsWith('.test.ts')).sort();

export function filesOf(shard: Shard): string[] {
  if (shard === 'hub') return HUB;
  if (shard === '2') return SECOND;
  if (shard === '3') return THIRD;
  if (shard === 'webkit') return [...WEBKIT, ...WEBKIT_TOO];
  return testFiles().filter(name => ![...HUB, ...WEBKIT, ...SECOND, ...THIRD].includes(name));
}

/** How many tests a file declares: a floor for what it runs, as a loop declares once and runs more. */
export const declared = (source: string) => source.match(/^\s*test(\.\w+)?\(/gm)?.length ?? 0;

/**
 * The files of `names` that the JUnit `report` shows as not run in full. Bun passes over a file it
 * does not find, so a green run alone does not say that every test ran (#1989).
 */
export function short(report: string, names: string[], source: (name: string) => string): string[] {
  const ran = new Map<string, number>();
  for (const [, file, tests] of report.matchAll(/<testsuite name="(test\/[^"]+)" file="\1" tests="(\d+)"/g)) ran.set(file!, Number(tests));
  return names.flatMap(name => {
    const [got, want] = [ran.get(`test/${name}`) ?? 0, Math.max(1, declared(source(name)))];
    return got < want ? [`test/${name}: ran ${got} tests, declares ${want}`] : [];
  });
}

/** `true` runs the tests under Node, as before #1989: the way back, if Bun fails them. */
export const ON_NODE: boolean = false;

function run(files: string[], env = process.env): number {
  // Also for `node test/shards.ts`, as the merge gate's WebKit run calls it in an image with no Bun.
  if (ON_NODE || !process.versions.bun) return spawnSync('node', ['--test', ...files.map(name => here + name)], {stdio: 'inherit', env}).status ?? 1;
  const dir = mkdtempSync(join(tmpdir(), 'shard-'));
  try {
    const report = join(dir, 'junit.xml');
    const cores = availableParallelism();
    const args = ['test', `--parallel=${cores}`, `--max-concurrency=${cores}`, '--timeout=60000', '--reporter=junit', `--reporter-outfile=${report}`];
    const {status} = spawnSync(process.execPath, [...args, ...files.map(name => `./test/${name}`)], {cwd: join(here, '..'), stdio: 'inherit', env});
    if (status !== 0) return status ?? 1;
    const missing = short(readFileSync(report, 'utf8'), files, name => readFileSync(join(here, name), 'utf8'));
    for (const line of missing) console.error(line);
    return missing.length ? 1 : 0;
  } finally {
    rmSync(dir, {recursive: true, force: true});
  }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const asked = process.argv[2];
  const shard = SHARDS.find(name => name === asked);
  if (!shard && asked !== 'all') throw new Error(`name a shard: ${SHARDS.join(', ')} or all`);
  const env = {...process.env, ...(shard === 'webkit' && {AGENT_FLEET_TEST_ENGINE: 'webkit'})};
  process.exit(run(shard ? filesOf(shard) : testFiles(), env));
}
