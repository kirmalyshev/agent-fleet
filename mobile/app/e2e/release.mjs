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

// A slow runner's "Pixel Launcher isn't responding" covers the app: no such dialogs, and one
// already up is closed.
execFileSync('adb', ['shell', 'settings', 'put', 'global', 'hide_error_dialogs', '1']);
execFileSync('adb', ['shell', 'am', 'broadcast', '-a', 'android.intent.action.CLOSE_SYSTEM_DIALOGS']);

const driver = await remote({
  hostname: '127.0.0.1',
  port: 4723,
  logLevel: 'warn',
  connectionRetryTimeout: 900000,
  capabilities: {platformName: 'Android', 'appium:automationName': 'UiAutomator2', 'appium:app': app, 'appium:autoGrantPermissions': true, 'appium:newCommandTimeout': 600},
});

// The web view gives a page's text and kinds of control, not its ids.
// The first of them: a board says "Inbox" more than once.
const showing = text => driver.$(`(//*[contains(@text, "${text}") or contains(@content-desc, "${text}")])[1]`);
const button = text => driver.$(`//android.widget.Button[@text="${text}" or @content-desc="${text}"]`);
const field = () => driver.$('//android.widget.EditText');
const see = async (element, what, timeout = 60000) => (await element).waitForDisplayed({timeout, timeoutMsg: what});
const tap = async text => {
  await see(button(text), `no button ${text}`);
  await (await button(text)).click();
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
  // A step that failed may have ended the app: the next one starts it anew.
  if (!results.at(-1).ok) {
    await driver.execute('mobile: terminateApp', {appId});
    await driver.execute('mobile: activateApp', {appId});
  }
}

await step('01-the-scanner-opens', async () => {
  await tap('Scan the QR code');
  await tap('Cancel');
});
await step('02-pairs-and-shows-the-board', async () => {
  await see(field(), 'no field for the link');
  await (await field()).setValue(hubs('link', 'a'));
  await tap('Continue');
  await see(showing('Pair with this hub?'), 'the link was not read');
  await tap('Pair');
  await see(showing('Inbox'), 'the board never came', 90000);
});
await step('03-the-board-is-there-after-a-restart', async () => {
  await driver.execute('mobile: terminateApp', {appId});
  await driver.execute('mobile: activateApp', {appId});
  await see(showing('Inbox'), 'the board did not come back', 90000);
});

await driver.deleteSession();
process.exitCode = results.every(r => r.ok) ? 0 : 1;
