// The browser a test file runs in: Chromium, or WebKit where CI runs the file a second time in
// Safari's engine (`WEBKIT_TOO` in `shards.ts`).
import {chromium, webkit} from 'playwright';

export const isWebKit = process.env.AGENT_FLEET_TEST_ENGINE === 'webkit';
export const engine = isWebKit ? webkit : chromium;
