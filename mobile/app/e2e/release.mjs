// Drives the release APK on an emulator. A release build opens no web view to a debugger, so
// this sees and touches only what a person could. Invented hubs.
import {execFileSync} from 'node:child_process';
import {mkdirSync, writeFileSync} from 'node:fs';
import {remote} from 'webdriverio';

const [, app, work] = process.argv.slice(2);
const appId = 'io.github.kirmalyshev.agentfleet.phone';
const out = `${work}/out`;
mkdirSync(out, {recursive: true});
const hubs = (cmd, which) => execFileSync(`${import.meta.dirname}/hubs.sh`, [cmd, which, work], {encoding: 'utf8'}).trim();

const driver = await remote({
  hostname: '127.0.0.1',
  port: 4723,
  logLevel: 'warn',
  connectionRetryTimeout: 900000,
  capabilities: {platformName: 'Android', 'appium:automationName': 'UiAutomator2', 'appium:app': app, 'appium:autoGrantPermissions': true, 'appium:newCommandTimeout': 600},
});

// A web page's `id` is its node's resource id.
const byId = id => driver.$(`android=new UiSelector().resourceId("${id}")`);
const showing = text => driver.$(`//*[contains(@text, "${text}") or contains(@content-desc, "${text}")]`);
const see = async (element, what, timeout = 60000) => (await element).waitForDisplayed({timeout, timeoutMsg: what});
const tap = async id => {
  await see(byId(id), `no #${id}`);
  await (await byId(id)).click();
};

const results = [];
async function step(name, run) {
  try {
    await run();
    results.push({name, ok: true});
  } catch (e) {
    results.push({name, ok: false, note: String(e.message).slice(0, 800)});
    const source = await driver.getPageSource().catch(() => '');
    writeFileSync(`${out}/${name}.xml`, source.replace(/agentfleet:[^"]*/g, '(link)'));
  }
  console.log(JSON.stringify(results.at(-1)));
  writeFileSync(`${out}/results.json`, JSON.stringify(results, null, 2));
  await driver.saveScreenshot(`${out}/${name}.png`).catch(() => {});
}

await step('01-the-scanner-opens', async () => {
  await tap('scan');
  await see(byId('cancel-scan'), 'no scanner');
  await tap('cancel-scan');
});
await step('02-pairs-and-shows-the-board', async () => {
  await see(byId('link'), 'no field for the link');
  await (await byId('link')).setValue(hubs('link', 'a'));
  await tap('read');
  await tap('pair');
  await see(showing('Inbox'), 'the board never came', 90000);
});
await step('03-the-board-is-there-after-a-restart', async () => {
  await driver.execute('mobile: terminateApp', {appId});
  await driver.execute('mobile: activateApp', {appId});
  await see(showing('Inbox'), 'the board did not come back', 90000);
});

await driver.deleteSession();
process.exitCode = results.every(r => r.ok) ? 0 : 1;
