// Which test files each web job of CI runs: `node test/shards.ts <1|2|3|hub|webkit>`. `npm test` runs all.
import {spawnSync} from 'node:child_process';
import {readdirSync} from 'node:fs';
import {fileURLToPath} from 'node:url';

export const SHARDS = ['1', '2', '3', 'hub', 'webkit'] as const;
export type Shard = (typeof SHARDS)[number];

/** Needs the built hub, so the `host-install` job runs it. */
export const HUB = ['panes.tmux.browser.test.ts'];
/** Needs WebKit, which only its own job installs. */
export const WEBKIT = ['startNew.webkit.browser.test.ts'];
/** What Safari must do too: these run in Chromium with the others, and once more in WebKit's job. */
export const WEBKIT_TOO = ['command.browser.test.ts', 'goals.browser.test.ts', 'goalsPresses.browser.test.ts', 'late.browser.test.ts', 'options.browser.test.ts', 'phoneInbox.browser.test.ts'];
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

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const shard = SHARDS.find(name => name === process.argv[2]);
  if (!shard) throw new Error(`name a shard: ${SHARDS.join(', ')}`);
  const env = {...process.env, ...(shard === 'webkit' && {AGENT_FLEET_TEST_ENGINE: 'webkit'})};
  const {status} = spawnSync(process.execPath, ['--test', ...filesOf(shard).map(name => here + name)], {stdio: 'inherit', env});
  process.exit(status ?? 1);
}
