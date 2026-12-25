// Drives the app on a simulator or emulator through Appium and types with the on-screen keyboard.
// Every step is recorded as pass or fail with a picture; the run goes on after a failure.
import {execFileSync} from 'node:child_process';
import {mkdirSync, readFileSync, writeFileSync, existsSync} from 'node:fs';
import {remote} from 'webdriverio';

const [system, app, work, out, scratch, hubBin] = process.argv.slice(2);
const isIos = system === 'ios';
mkdirSync(out, {recursive: true});
const results = [];
const sleep = ms => new Promise(done => setTimeout(done, ms));

const driver = await remote({
  hostname: '127.0.0.1',
  port: 4723,
  logLevel: 'warn',
  strictSelectors: false,
  connectionRetryTimeout: 900000,
  capabilities: isIos
    ? {platformName: 'iOS', 'appium:automationName': 'XCUITest', 'appium:udid': process.env.UDID, 'appium:app': app, 'appium:wdaLaunchTimeout': 600000, 'appium:forceAppLaunch': true, 'appium:newCommandTimeout': 600}
    : {platformName: 'Android', 'appium:automationName': 'UiAutomator2', 'appium:app': app, 'appium:autoGrantPermissions': true, 'appium:newCommandTimeout': 600},
});
if (!isIos) await driver.updateSettings({enableMultiWindows: true});
const appId = 'dev.agentfleet.proof';

const lit = s => (s.includes('"') ? `'${s}'` : `"${s}"`);
const attrs = isIos ? ['name', 'label', 'value'] : ['text', 'content-desc'];
const containing = text => `//*[${attrs.map(a => `contains(@${a},${lit(text)})`).join(' or ')}]`;
const exactly = names => `//*[${names.flatMap(n => attrs.map(a => `@${a}=${lit(n)}`)).join(' or ')}]`;

async function shot(name) {
  await driver.saveScreenshot(`${out}/${system}-${name}.png`).catch(e => console.log('no picture', e.message));
  writeFileSync(`${out}/${system}-${name}.xml`, await driver.getPageSource().catch(e => e.message));
}
async function step(name, run) {
  const started = Date.now();
  // The emulator's "isn't responding" dialog over the app.
  if (!isIos) {
    const wait = await driver.$('//*[@resource-id="android:id/aerr_wait"]');
    if (await wait.isExisting()) {
      console.log(`${name}: closed an "isn't responding" dialog`);
      await wait.click().catch(() => {});
    }
  }
  try {
    const note = await run();
    results.push({name, ok: true, note});
  } catch (e) {
    results.push({name, ok: false, note: String(e.message).slice(0, 600)});
  }
  console.log(JSON.stringify({...results.at(-1), seconds: (Date.now() - started) / 1000}));
  await shot(name);
  writeFileSync(`${out}/${system}-results.json`, JSON.stringify(results, null, 2));
}
const see = (text, ms = 30000) => driver.$(containing(text)).waitForExist({timeout: ms, timeoutMsg: `never seen: ${text}`});
async function tap(xpath) {
  const el = await driver.$(xpath);
  await el.waitForExist({timeout: 15000, timeoutMsg: `not there: ${xpath}`});
  await el.click();
}

const host = execFileSync('uname', ['-n'], {encoding: 'utf8'}).trim();
const fleet = (...args) =>
  execFileSync(hubBin, ['--instance', 'proof', '--token-file', `${work}/token`, '--hub', 'http://127.0.0.1:17710', '--as', `agent:${host}/demo/shop-lead`, ...args], {env: {...process.env, AGENT_FLEET_HOME: `${work}/fleet`}});
function ask(id, question) {
  fleet('task', 'add', id, '--title', question);
  fleet('ask', id, question, '--rule', 'demo rule', '--why', 'The proof needs a question on the board.');
}

const typed = () => (existsSync(`${work}/coordinator.typed`) ? readFileSync(`${work}/coordinator.typed`, 'utf8') : '');
/** What the program in the pane read since `from`, once it is `want` or 15 s are over. */
async function got(from, want) {
  for (const end = Date.now() + 15000; Date.now() < end && typed().slice(from) !== want; ) await sleep(200);
  await sleep(1000); // anything late, a composition's end, counts too
  const read = typed().slice(from);
  if (read !== want) throw new Error(`the program read ${JSON.stringify(read)}, not ${JSON.stringify(want)}`);
  return `read ${JSON.stringify(read)}`;
}

// Keys of the on-screen keyboard. A letter is tapped wherever it is, whatever case the keyboard shows.
const NAMED = isIos
  ? {' ': ['space', 'пробел'], '\r': ['Return', 'return', 'ввод'], '\b': ['delete', 'удалить'], next: ['Next keyboard'], symbols: ['more', 'numbers', '123'], letters: ['more', 'letters', 'ABC']}
  : {' ': ['Space', 'Пробел'], '\r': ['Enter', 'Return', 'Done', 'Go', 'Ввод', 'Перейти'], '\b': ['Delete', 'Удалить'], next: ['Switch to next language', 'Language switch', 'Next language'], symbols: ['Symbol keyboard'], letters: ['Letter keyboard'], '-': ['Dash']};
const keyboardRoot = isIos ? '//XCUIElementTypeKeyboard' : '//*[contains(@package,"inputmethod")]';
async function press(ch) {
  const names = NAMED[ch] ?? [ch, ch.toUpperCase()];
  // iOS keeps the globe key outside the keyboard element.
  const root = isIos && ch === 'next' ? '' : keyboardRoot;
  const xpath = `${root}//*[${names.flatMap(n => attrs.map(a => `@${a}=${lit(n)}`)).join(' or ')}]`;
  await tap(xpath);
}
const keys = async text => {
  for (const ch of text) await press(ch);
};
const bar = label => tap(isIos ? containing(label) : containing(label));

/** The keyboard up over the pane, without moving from the page it is on. */
async function focusTerminal() {
  if (await driver.$(keyboardRoot).isExisting()) return;
  await tap(isIos ? '//XCUIElementTypeTextField' : '(//android.widget.EditText[not(@hint="Terminal input") and not(@text="Terminal input")])[last()]');
  await driver.$(keyboardRoot).waitForExist({timeout: 15000, timeoutMsg: 'the keyboard did not open'});
  await sleep(2000);
}
async function openPane() {
  await bar('Panes');
  await sleep(1000);
  await tap(containing('Coordinator'));
  await sleep(3000);
  await focusTerminal();
}
const gatewayPid = () => Number(readFileSync(`${work}/gateway.pid`, 'utf8'));
const onApp = what => driver.execute(`mobile: ${what}`, isIos ? {bundleId: appId} : {appId});

await step('01-board-loads', async () => {
  await see('Inbox', 90000);
});
// Control: the same taps into an ordinary text box of the board, not a terminal. What is lost
// here is lost by the emulator or the driver, not by the terminal.
// Control: the hub's typing with no page and no keyboard, one character a message, straight to
// the hub. What is lost here is the hub's or tmux's.
await step('01a-control-hub-alone', async () => {
  const origin = 'http://127.0.0.1:17710';
  const token = readFileSync(`${work}/token`, 'utf8').trim();
  const socket = new WebSocket(`ws://127.0.0.1:17710/board/pane?agent=${encodeURIComponent(`agent:${host}/demo/coordinator`)}`, {
    protocols: ['agent-fleet.pane', `token.${Buffer.from(token).toString('hex')}`],
    headers: {Origin: origin},
  });
  await new Promise((open, failed) => {
    socket.onopen = open;
    socket.onerror = () => failed(new Error('no socket to the hub'));
  });
  await sleep(1000);
  const from = typed().length;
  const want = 'git status\r'.repeat(20);
  for (const text of want) {
    socket.send(JSON.stringify({type: 'text', text}));
    await sleep(150);
  }
  try {
    return await got(from, want);
  } finally {
    socket.close();
  }
});
await step('01b-control-text-box', async () => {
  await tap(isIos ? '//XCUIElementTypeTextView' : '//android.widget.EditText');
  await driver.$(keyboardRoot).waitForExist({timeout: 15000, timeoutMsg: 'the keyboard did not open'});
  await sleep(2000);
  const want = 'git status '.repeat(10);
  await keys(want);
  await sleep(2000);
  const box = await driver.$(isIos ? '//XCUIElementTypeTextView' : '//android.widget.EditText');
  const read = (isIos ? await box.getAttribute('value') : await box.getText()) ?? '';
  await driver.hideKeyboard().catch(() => {});
  const note = `${read.length} of ${want.length} characters: ${JSON.stringify(read)}`;
  if (read.toLowerCase().trimEnd() !== want.trimEnd()) throw new Error(note);
  return note;
});
await step('02-live-update', async () => {
  ask('blue', 'Ship the blue button?');
  await see('Ship the blue button?');
});
// Gboard keeps its own list of languages; the Russian layout is added as a person would.
if (!isIos)
  await step('02b-add-russian-keyboard', async () => {
    try {
      execFileSync('adb', ['shell', 'am', 'start', '-n', 'com.google.android.inputmethod.latin/com.google.android.apps.inputmethod.latin.preference.SettingsActivity']);
      await sleep(3000);
      await shot('02b-settings');
      await tap(containing('Languages'));
      await tap(containing('Add keyboard'));
      await sleep(2000);
      await shot('02b-add');
      await tap('//android.widget.EditText');
      execFileSync('adb', ['shell', 'input', 'text', 'Russian']);
      await sleep(2000);
      await shot('02b-search');
      await tap(containing('Русский'));
      await sleep(1000);
      await shot('02b-layout');
      await tap(containing('Done'));
      // Gboard saves after the screen closes: stopped at once, it can lose the choice.
      await sleep(10000);
      return 'added';
    } catch (e) {
      await shot('02b-failed');
      throw e;
    } finally {
      execFileSync('adb', ['shell', 'am', 'force-stop', 'com.google.android.inputmethod.latin']);
      await onApp('activateApp');
    }
  });
await step('03-pane-opens-with-keyboard', openPane);
await step('04-latin-and-enter', async () => {
  const from = typed().length;
  await keys('git status\r');
  return got(from, 'git status\r');
});
await step('05-no-autocorrect', async () => {
  const from = typed().length;
  await keys('teh x\r');
  return got(from, 'teh x\r');
});
await step('06-backspace', async () => {
  const from = typed().length;
  await keys('lss\b\r');
  return got(from, 'lss\x7f\r');
});
// Smart dashes and quotes would change a command; the pair is typed on the symbols page.
await step('06b-dashes-and-quotes', async () => {
  const from = typed().length;
  await press('symbols');
  try {
    await keys('--""');
    await press('\r');
    return await got(from, '--""\r');
  } finally {
    await press('letters').catch(() => {});
  }
});
// Whether what follows Enter depends on how soon it comes.
await step('06c-enter-after-a-pause', async () => {
  const from = typed().length;
  await keys('ab');
  await sleep(3000);
  await press('\r');
  return got(from, 'ab\r');
});
await step('06e-a-long-line', async () => {
  const line = 'the quick brown fox jumps over the lazy dog\r';
  const from = typed().length;
  await keys(line);
  return got(from, line);
});
// The globe key where Gboard shows one; in the no-suggestions mode the system's keyboard picker.
async function otherLanguage(name) {
  if (isIos) return press('next');
  try {
    await press('next');
  } catch {
    await tap('//*[@content-desc="Switch input method"]');
    await sleep(2000);
    await shot(`07-picker-${name}`);
    await tap(containing(name)).catch(async e => {
      await driver.back();
      throw e;
    });
  }
  await sleep(1500);
  await shot(`07-switched-${name}`);
}
await step('07-cyrillic', async () => {
  await otherLanguage('Русский');
  await sleep(1000);
  const from = typed().length;
  try {
    await keys('привет мир\r');
    return await got(from, 'привет мир\r');
  } finally {
    await otherLanguage('English').catch(() => {});
    await sleep(1000);
  }
});
// The same line ten times: how often a character is lost.
await step('07b-twenty-lines-220-characters', async () => {
  const wrong = [];
  for (let i = 0; i < 20; i++) {
    const from = typed().length;
    await keys('git status\r');
    await got(from, 'git status\r').catch(() => wrong.push(typed().slice(from)));
  }
  if (wrong.length) throw new Error(`${wrong.length} of 20 lines differ: ${JSON.stringify(wrong)}`);
  return '20 of 20 exact';
});
await step('07c-ten-lines-paced', async () => {
  const wrong = [];
  for (let i = 0; i < 10; i++) {
    const from = typed().length;
    for (const ch of 'git status\r') {
      await press(ch);
      await sleep(700);
    }
    await got(from, 'git status\r').catch(() => wrong.push(typed().slice(from)));
  }
  if (wrong.length) throw new Error(`${wrong.length} of 10 lines differ: ${JSON.stringify(wrong)}`);
  return '10 of 10 exact';
});
await step('08-key-row', async () => {
  const from = typed().length;
  for (const name of ['Esc', 'Ctrl+C', 'Up', 'Down', 'Left', 'Right']) await tap(exactly([name]));
  return got(from, '\x1b\x03\x1b[A\x1b[B\x1b[D\x1b[C');
});
await step('09-after-background', async () => {
  await driver.execute('mobile: backgroundApp', {seconds: 60});
  await sleep(3000);
  await focusTerminal();
  const from = typed().length;
  await keys('back\r');
  return got(from, 'back\r');
});
await step('10-pane-after-gateway', async () => {
  process.kill(gatewayPid());
  await sleep(5000);
  await shot('10-pane-gateway-gone');
  await sleep(60000);
  execFileSync(scratch, ['gateway', work]);
  await sleep(8000);
  await focusTerminal();
  const from = typed().length;
  await keys('again\r');
  return got(from, 'again\r');
});
await step('11-board-after-gateway', async () => {
  await driver.hideKeyboard().catch(() => {});
  await onApp('terminateApp');
  await onApp('activateApp');
  await see('Inbox', 60000);
  await bar('Inbox');
  process.kill(gatewayPid());
  await see('unreachable', 30000);
  await shot('11-board-gateway-gone');
  await sleep(60000);
  execFileSync(scratch, ['gateway', work]);
  ask('green', 'Ship the green button?');
  await see('Ship the green button?', 60000);
  return 'said unreachable, then showed a new question with no reload';
});
await step('12-start-with-no-gateway', async () => {
  await onApp('terminateApp');
  process.kill(gatewayPid());
  await onApp('activateApp');
  await see('hub not reachable', 60000);
  await shot('12-start-said');
  execFileSync(scratch, ['gateway', work]);
  await see('Inbox', 60000);
  return 'said hub not reachable, then loaded by itself';
});
// A link that goes silent and is not closed, as after sleep or a change of network. What is
// typed waits in the stopped process here; on a real network it would be lost.
await step('13-silent-link', async () => {
  await openPane();
  const from = typed().length;
  process.kill(gatewayPid(), 'SIGSTOP');
  try {
    await keys('silent\r');
    await sleep(75000);
    await shot('13-silent-link-after-75s');
  } finally {
    process.kill(gatewayPid(), 'SIGCONT');
  }
  return got(from, 'silent\r');
});

await driver.deleteSession();
console.log(JSON.stringify(results, null, 2));
process.exitCode = results.every(r => r.ok) ? 0 : 1;
