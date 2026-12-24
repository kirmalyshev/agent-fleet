// Which test files each web job of CI runs: `node test/shards.ts <1|2|hub>`. `npm test` runs all.
import {spawnSync} from 'node:child_process';
import {readdirSync} from 'node:fs';
import {fileURLToPath} from 'node:url';

export const SHARDS = ['1', '2', 'hub'] as const;
export type Shard = (typeof SHARDS)[number];

/** Needs the built hub, which only the `web-hub` job has. */
export const HUB = ['panes.tmux.browser.test.ts'];
/** The second machine's. The first takes every file named in neither list, so a new one runs. */
export const SECOND = ['inbox.browser.test.ts', 'oldAddressesMore.browser.test.ts', 'rest.browser.test.ts', 'tree.browser.test.ts'];

const here = fileURLToPath(new URL('.', import.meta.url));
export const testFiles = () => readdirSync(here).filter(name => name.endsWith('.test.ts')).sort();

export function filesOf(shard: Shard): string[] {
  if (shard === 'hub') return HUB;
  if (shard === '2') return SECOND;
  return testFiles().filter(name => !HUB.includes(name) && !SECOND.includes(name));
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const shard = SHARDS.find(name => name === process.argv[2]);
  if (!shard) throw new Error(`name a shard: ${SHARDS.join(', ')}`);
  const {status} = spawnSync(process.execPath, ['--test', ...filesOf(shard).map(name => here + name)], {stdio: 'inherit'});
  process.exit(status ?? 1);
}
