// Drives the app on a simulator or emulator through Appium, in its web view. Invented hubs.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {mkdirSync, writeFileSync} from 'node:fs';
import net from 'node:net';
import {remote} from 'webdriverio';

const [system, app, work] = process.argv.slice(2);
const isIos = system === 'ios';
const appId = 'io.github.kirmalyshev.agentfleet.phone';
const out = `${work}/out`;
mkdirSync(out, {recursive: true});
const sleep = ms => new Promise(done => setTimeout(done, ms));
const hubs = (...args) => execFileSync(`${import.meta.dirname}/hubs.sh`, [args[0], args[1], work, ...args.slice(2)], {encoding: 'utf8'}).trim();

const driver = await remote({
  hostname: '127.0.0.1',
  port: 4723,
  logLevel: 'warn',
  connectionRetryTimeout: 900000,
  capabilities: isIos
    ? {platformName: 'iOS', 'appium:automationName': 'XCUITest', 'appium:udid': process.env.UDID, 'appium:app': app, 'appium:wdaLaunchTimeout': 600000, 'appium:newCommandTimeout': 600, 'appium:webviewConnectTimeout': 30000}
    : {platformName: 'Android', 'appium:automationName': 'UiAutomator2', 'appium:app': app, 'appium:newCommandTimeout': 600},
});

async function inWeb() {
  await driver.waitUntil(async () => (await driver.getContexts()).some(c => String(c.id ?? c).startsWith('WEBVIEW')), {timeout: 60000, timeoutMsg: 'no web view'});
  const found = (await driver.getContexts()).map(c => String(c.id ?? c)).find(c => c.startsWith('WEBVIEW'));
  await driver.switchContext(found);
}
const page = script => driver.execute(script);
// The iOS driver can lose the page when a navigation moves it to another process: the app's log and
// the pictures had the board up while the driver saw none, for two minutes. So what is not seen is
// pictured, the web view attached anew and looked for once more, briefly: what was there all along
// is seen at once, and what is not there still fails. Each time is counted on its step.
let attachedAnew = 0;
const look = async (script, what, timeout, interval) => {
  const wait = ms => driver.waitUntil(() => page(script).catch(() => false), {timeout: ms, interval, timeoutMsg: what});
  return wait(timeout).catch(async () => {
    console.log(`not seen, attaching the web view anew: ${what}`);
    // The picture leaves the web view's context and enters it anew.
    await picture(`not-seen-${++attachedAnew}`);
    return wait(10000);
  });
};
const until = (script, what, timeout = 60000) => look(script, what, timeout, 500);
const onScreen = (id, timeout) => until(`return location.hostname !== '127.0.0.1' && document.getElementById('${id}')?.hidden === false`, `never on #${id}`, timeout);
// Whether a board was reached in this run: after a failed step, the app is waited for on its board.
let boarded = false;
const onBoard = async (what = 'the board never came', timeout) => {
  await until(`return location.hostname === '127.0.0.1' && document.body.innerText.includes('Inbox')`, what, timeout);
  boarded = true;
};
const said = text => until(`return ['said', 'wait-why'].some(id => document.getElementById(id)?.textContent.includes(${JSON.stringify(text)}))`, `never said: ${text}`);
const click = selector => page(`document.querySelector(${JSON.stringify(selector)}).click()`);
// The whole screen, the app's own views too, for a person to look at.
const picture = async name => {
  await driver.switchContext('NATIVE_APP');
  try {
    await driver.saveScreenshot(`${out}/pic-${name}.png`);
  } finally {
    await inWeb();
  }
};
// The strip above the board, which is the app's own view: the hub's name, and the way to the list.
// On iOS the text inside the button carries the name too, so the button is asked for, and by the
// end of its label: the list's buttons begin with a hub's name as well.
const button = label => `-ios predicate string:type == "XCUIElementTypeButton" AND label ${label}`;
const STRIP = isIos ? button('ENDSWITH ", switch hub"') : 'android=new UiSelector().className("android.widget.TextView").textStartsWith("demo-")';
const pressStrip = async () => {
  await driver.switchContext('NATIVE_APP');
  try {
    const strip = await driver.$(STRIP);
    // It is away while one types, and comes back after.
    await strip.waitForDisplayed({timeout: 20000});
    await strip.click();
  } finally {
    await inWeb();
  }
};
// The strip's first press is sometimes lost on iOS: the app's handler never ran and the board stayed
// (#3137). So a press is made once more when the board is still up some seconds after it. Never when
// the list is there or on its way, and never over a question: the words that would be lost, asked
// over the board by the app, are the press's answer, and a second press must not give it.
let pressedAgain = 0;
const QUESTION = isIos ? '-ios predicate string:type == "XCUIElementTypeStaticText" AND label CONTAINS "Unsent words on"' : 'android=new UiSelector().textContains("Unsent words on")';
// Native first: the driver can see the old page until the web view is attached anew, so the page is
// asked last, after the attach. Any driver error counts as no: the press is not repeated.
const stillBoardNoQuestion = async () => {
  try {
    await driver.switchContext('NATIVE_APP');
    let free = false;
    try {
      const question = await (await driver.$(QUESTION)).isDisplayed().catch(() => true);
      const strip = await (await driver.$(STRIP)).isDisplayed().catch(() => false);
      free = !question && strip;
    } finally {
      await inWeb();
    }
    if (!free) return false;
    return await page(`return location.hostname === '127.0.0.1' && document.body.innerText.includes('Inbox') && !document.body.innerText.includes('Unsent words on') && document.getElementById('ask')?.hidden !== false`);
  } catch {
    return false;
  }
};
const toHubs = async () => {
  await pressStrip();
  // A press taken shows the list in a moment; from the board, it is pressed once more after 3 s.
  await driver.waitUntil(() => page(`return document.getElementById('home')?.hidden === false`).catch(() => false), {timeout: 3000, interval: 300}).catch(() => {});
  // iOS only: the lost press is seen there; on Android a lost press stays red.
  if (isIos && (await stillBoardNoQuestion())) {
    pressedAgain++;
    console.log(`strip: the first press was not taken, pressed again (${pressedAgain} so far)`);
    await pressStrip();
  }
  await onScreen('home');
};
const listed = () => page(`return [...document.querySelectorAll('#list li button:first-child')].map(b => b.textContent)`);
const openHub = name => page(`[...document.querySelectorAll('#list li button:first-child')].find(b => b.textContent.startsWith(${JSON.stringify(name)})).click()`);
/** What `script` resolves to in the page. */
const awaited = script => driver.execute(`return (async () => { ${script} })().catch(e => "threw: " + e)`);

async function pair(which, over = link => link) {
  // The hub may name itself already: one name, ours.
  const link = over(`${hubs('link', which).replace(/&name=[^&]*/, '')}&name=demo-${which}`);
  // With a hub paired already, the form is behind its button.
  await click('#add');
  await (await driver.$('#link')).setValue(link);
  await click('#read');
  await onScreen('confirm');
  const who = await page(`return document.getElementById('who').textContent`);
  assert.match(who, new RegExp(`^demo-${which} \\(.+:\\d+\\)$`), 'the name and the address are shown first');
  await (await driver.$('#device')).setValue('e2e');
  await click('#pair');
  await onBoard();
}

const restart = async () => {
  await driver.switchContext('NATIVE_APP');
  const id = isIos ? {bundleId: appId} : {appId};
  await driver.execute('mobile: terminateApp', id);
  await driver.execute('mobile: activateApp', id);
  await inWeb();
};
const results = [];
async function step(name, run) {
  const anew = attachedAnew;
  const again = pressedAgain;
  // Said in the note each time a press was lost, with the count of this step, so a frequent loss shows.
  const lost = () => (pressedAgain > again ? `strip: the first press was not taken, pressed again ${pressedAgain - again} time(s) in this step` : '');
  try {
    const note = await run();
    const said = [note, lost()].filter(Boolean).join('; ');
    results.push({name, ok: true, ...(said ? {note: said} : {})});
  } catch (e) {
    results.push({name, ok: false, note: [String(e.message).slice(0, 800), lost()].filter(Boolean).join('; ')});
  }
  if (attachedAnew > anew) results.at(-1).attachedAnew = attachedAnew - anew;
  console.log(JSON.stringify(results.at(-1)));
  writeFileSync(`${out}/results.json`, JSON.stringify(results, null, 2));
  await driver.saveScreenshot(`${out}/${name}.png`).catch(() => {});
  // The next step begins clean, not on what this one left up. A web view is not the board: where a
  // board was reached, the app is waited for on it, so the next step does not stand on its own page.
  if (!results.at(-1).ok) {
    await restart().catch(() => {});
    if (boarded) await onBoard('no board after the restart', 60000).catch(() => {});
  }
}

await inWeb();
if (!isIos)
  await step('00-keyboard-is-told-no-suggestions', async () => {
    const adb = (...args) => execFileSync('adb', ['shell', ...args], {encoding: 'utf8'});
    // A slow emulator puts "Application Not Responding" windows of its own over the app, and
    // they take the input focus (#2236).
    adb('settings', 'put', 'global', 'hide_error_dialogs', '1');
    await onScreen('home');
    const link = await driver.$('#link');
    // TEXT, VARIATION_VISIBLE_PASSWORD, FLAG_NO_SUGGESTIONS.
    const wanted = 'inputType=0x80091';
    const end = Date.now() + 20000;
    let types = [];
    let focus;
    do {
      focus = adb('dumpsys', 'window').match(/mCurrentFocus=.*/)?.[0] ?? 'no mCurrentFocus';
      // One that was up already stays until its program is gone.
      const stuck = focus.match(/Application (?:Not Responding|Error): ([\w.]+)/)?.[1];
      if (stuck && stuck !== appId) adb('am', 'force-stop', stuck);
      else if (focus.includes(`${appId}/`)) await link.click();
      // Another program's window is over ours.
      else await driver.activateApp(appId);
      await sleep(1000);
      types = adb('dumpsys', 'input_method').match(/inputType=0x[0-9a-f]+/g) ?? [];
    } while (!types.includes(wanted) && Date.now() < end);
    assert.ok(types.includes(wanted), `the keyboard was told ${types.join(' ')}; ${focus}`);
  });
await step('01-pairs-and-shows-the-board', async () => {
  // A simulator's first launch has taken 108 s to load the app's page.
  const since = Date.now();
  await onScreen('home', 180000);
  const note = `first screen after ${Math.round((Date.now() - since) / 1000)} s`;
  await pair('a');
  return note;
});
if (isIos)
  await step('01b-the-board-is-clear-of-the-status-bar', async () => {
    await driver.switchContext('NATIVE_APP');
    try {
      const screen = await driver.getWindowRect();
      // WebKit's tree names the web view more than once: every one of them is inside.
      const views = await driver.$$('-ios class chain:**/XCUIElementTypeWebView');
      let seen = 0;
      for await (const view of views) {
        const {y} = await view.getLocation();
        const {height} = await view.getSize();
        assert.ok(y >= 40 && y + height <= screen.height - 20, `a web view is at ${y}, ${height} high, of ${screen.height}`);
        seen++;
      }
      assert.ok(seen > 0, 'no web view found');
    } finally {
      await inWeb();
    }
  });
await step('01c-the-name-is-the-apps-own-strip-above-the-page', async () => {
  await driver.switchContext('NATIVE_APP');
  try {
    // The whole screen: a picture taken in the page's context has no strip in it.
    await driver.saveScreenshot(`${out}/01c-strip-native.png`);
    const rect = async el => ({...(await el.getLocation()), ...(await el.getSize())});
    const strip = await driver.$(STRIP);
    // A web view is in the tree twice: the view, and inside it the page. Ours is the outer one, the
    // one the app lays out, so the larger; in a tie the first in the tree, which holds the other.
    let rects = [];
    const view = async () => {
      rects = [];
      for (const el of await driver.$$(isIos ? '-ios class chain:**/XCUIElementTypeWebView' : 'android.webkit.WebView')) rects.push(await rect(el));
      assert.ok(rects.length, 'no web view');
      return rects.reduce((a, b) => (b.width * b.height > a.width * a.height ? b : a));
    };
    const seen = async () => `strip ${JSON.stringify(await rect(strip).catch(() => 'gone'))}, web views ${JSON.stringify(rects)}`;
    const {y: top, height: high} = await rect(strip);
    // iOS counts in points; Android in pixels, `density / 160` of them to one.
    const point = isIos ? 1 : Number(execFileSync('adb', ['shell', 'wm', 'density'], {encoding: 'utf8'}).match(/\d+(?=\s*$)/)[0]) / 160;
    const at = (await view()).y;
    const said = await seen();
    console.log(said);
    assert.ok(Math.abs(high / point - 32) <= 1, `the strip is ${high / point} high: ${said}`);
    assert.ok(Math.abs(at - (top + high)) <= 1, `the page begins at ${at}, the strip ends at ${top + high}: ${said}`);
    // Where the app has the page, and whether it shows the strip. Android: from the app's own view
    // tree, because Appium keeps a web view's old bounds while the keyboard changes them (its rects
    // stayed 2125 high over a page 1392 high).
    let dumped = '';
    const layout = async () => {
      if (isIos) return {strip: await strip.isDisplayed().catch(() => false), page: (await view()).y};
      const lines = execFileSync('adb', ['shell', 'dumpsys', 'activity', 'top'], {encoding: 'utf8'}).split('\n');
      const i = lines.findLastIndex(line => line.includes('.RustWebView{'));
      assert.ok(i >= 0, 'no web view in the view tree');
      // `Class{hash V......... ........ left,top-right,bottom ...}`; the strip is the view after the page's.
      const [web, label] = [lines[i], lines[i + 1]].map(line => line.match(/\{\S+ (\S)\S* \S+ -?\d+,(-?\d+)-/));
      dumped = `${lines[i].trim()} | ${lines[i + 1].trim()}`;
      return {strip: label[1] === 'V', page: Number(web[2])};
    };
    const is = async (shown, y) => {
      const now = await layout();
      return now.strip === shown && Math.abs(now.page - y) <= 1;
    };
    assert.ok(await is(true, top + high), `before typing: ${dumped || (await seen())}`);
    console.log(dumped);
    // While one types: no strip, and the page where the strip was.
    const composer = async () => (await driver.$$(isIos ? '-ios class chain:**/XCUIElementTypeTextView' : 'android.widget.EditText'))[0];
    const keyboard = ms => driver.waitUntil(() => driver.isKeyboardShown(), {timeout: ms}).then(() => true, () => false);
    // Whether the page's field has the focus, read in the page; the app's own context again after.
    const hasFocus = async () => {
      await inWeb();
      try {
        return await page(`return document.activeElement?.tagName === 'TEXTAREA'`);
      } finally {
        await driver.switchContext('NATIVE_APP');
      }
    };
    const field = await composer();
    assert.ok(field, `no field: ${said}`);
    await field.click();
    let shown = await keyboard(8000);
    if (!shown) {
      // A tap the page did not take leaves the field without the focus: the field is tapped once more.
      // With the focus, the keyboard is only late, and the wait goes on.
      const focus = await hasFocus();
      if (focus) shown = await keyboard(20000);
      else {
        await (await composer()).click();
        shown = await keyboard(20000);
      }
      if (!shown) {
        const now = await hasFocus();
        assert.fail(focus
          ? `no keyboard, and the field has the focus (${now}): a finding about the app, not the test`
          : now
            ? `no keyboard after a second tap, and the field has the focus now (${now}): a finding about the app, not the test`
            : `no keyboard after a second tap; the field has no focus (${now}): the tap does not reach it`);
      }
    }
    await driver.waitUntil(() => is(false, top), {timeout: 10000}).catch(async () => assert.fail(`the strip stayed with the keyboard up: ${dumped || (await seen())}`));
    await driver.saveScreenshot(`${out}/01c-keyboard-up.png`);
    await inWeb();
    await page('document.activeElement.blur()');
    await driver.switchContext('NATIVE_APP');
    await driver.waitUntil(() => is(true, top + high), {timeout: 10000}).catch(async () => assert.fail(`the strip did not come back: ${dumped || (await seen())}`));
    return said;
  } finally {
    await inWeb();
  }
});
await step('02-the-hubs-page-may-call-nothing', async () => {
  for (const command of ['hubs', 'open', 'forget', 'start_over', 'plugin:barcode-scanner|scan', 'plugin:event|listen']) {
    // Only the hub's own page is asked: the app's page while it connects may call, so it proves nothing.
    // The page is checked again in the same script that calls, so no navigation falls between.
    const here = await page('return location.hostname');
    assert.equal(here, '127.0.0.1', `${command}: not on the hub's page: ${here}`);
    const got = await awaited(`if (location.hostname !== '127.0.0.1') return "not on the hub's page: " + location.hostname; return await window.__TAURI_INTERNALS__.invoke(${JSON.stringify(command)}, {id: 'x'}).then(() => 'allowed', e => 'refused: ' + e);`);
    assert.match(String(got), /^refused/, `${command}: ${got}`);
  }
});
await step('03-the-hubs-page-goes-nowhere-else', async () => {
  const origin = await page('return location.origin');
  for (const to of ['https://example.com/', 'http://127.0.0.1:1/', isIos ? 'tauri://localhost/' : 'http://tauri.localhost/']) {
    await page(`location.assign(${JSON.stringify(to)})`);
    await sleep(3000);
    assert.equal(await page('return location.origin'), origin, `went to ${to}`);
  }
});
await step('04-a-second-hub-is-a-second-write-to-the-key-store', async () => {
  await toHubs();
  await pair('b');
  await toHubs();
  assert.equal((await listed()).length, 2);
});
// The app anew: it opens the hub that was open last.
await step('05-both-are-there-after-a-restart', async () => {
  await restart();
  await onBoard('the hub open last did not open');
  await toHubs();
  await sleep(4000);
  await picture('list');
  const names = await listed();
  assert.deepEqual(names.map(n => n.split(' ')[0]), ['demo-a', 'demo-b']);
});
// From the press to the board drawn with its rows: an upper bound, by the time one look takes.
// And its parts: the press to the navigation's start, and from there to the board drawn.
// `again`: seen only after the web view was attached anew, so the time is no measurement.
const drawn = async press => {
  const from = await page(`const at = Date.now(); ${press}; return at`);
  const seen = `location.hostname === '127.0.0.1' && document.body.innerText.includes('First steps') && !!document.querySelector('textarea')`;
  const anew = attachedAnew;
  const [at, began] = await look(`return ${seen} ? [Date.now(), performance.timeOrigin] : null`, 'the board was not drawn', 60000, 30);
  return {again: attachedAnew > anew, all: at - from, asked: Math.round(began - from), loaded: Math.round(at - began)};
};
// The element of the page that scrolls; how far it can differs from screen to screen.
const SCROLLER = `[...document.querySelectorAll('*')].find(e => e.scrollHeight > e.clientHeight + 20 && /auto|scroll/.test(getComputedStyle(e).overflowY))`;
await step('05b-the-way-back-keeps-words-files-and-the-place', async () => {
  try {
    const {all: first} = await drawn(`[...document.querySelectorAll('#list li button:first-child')].find(b => b.textContent.startsWith('demo-a')).click()`);
    console.log(`first load ${first} ms`);
    const words = 'A made-up task';
    await (await driver.$('textarea')).setValue(words);
    await page(`const input = document.querySelector('input[type=file]'); const files = new DataTransfer(); files.items.add(new File(['made up'], 'made-up.txt', {type: 'text/plain'})); input.files = files.files; input.dispatchEvent(new Event('change', {bubbles: true}))`);
    await until(`return document.body.innerText.includes('made-up.txt') && !document.querySelector('[data-attached="uploading"]')`, 'the file was not attached');
    await page(`document.activeElement.blur()`);
    await sleep(1000);
    const place = await page(`const e = ${SCROLLER}; if (e) e.scrollTop = 40; return e ? e.scrollTop : 0`);
    await sleep(1000);
    // The times first, each said at once: what is lost on the way is told after them.
    const took = [];
    const lost = [];
    const parts = [];
    const unseen = [];
    for (let go = 0; go < 10; go++) {
      await toHubs();
      const {again, all, asked, loaded} = await drawn(`document.getElementById('back').click()`);
      if (again) {
        unseen.push(go + 1);
        console.log(`back ${go + 1}: seen only after the web view was attached anew`);
      } else {
        took.push(all);
        parts.push(`${asked}+${loaded}`);
        console.log(`back ${go + 1}: ${all} ms: ${asked} to the navigation, ${loaded} to drawn`);
      }
      await sleep(1000);
      const kept = await page(`return {words: document.querySelector('textarea').value, file: document.body.innerText.includes('made-up.txt'), place: (${SCROLLER})?.scrollTop ?? 0}`);
      if (kept.words !== words || !kept.file || kept.place !== place) lost.push(`go ${go + 1}: ${JSON.stringify(kept)}`);
    }
    const sorted = [...took].sort((a, b) => a - b);
    const middle = Math.round((sorted[(sorted.length - 1) >> 1] + sorted[sorted.length >> 1]) / 2);
    const times = `back: middle ${middle} ms, worst ${sorted.at(-1)} ms of ${took.join(' ')}; to the navigation + to drawn: ${parts.join(' ')}; seen only after attaching anew: ${unseen.join(' ') || 'none'}; first load ${first} ms; place ${place}`;
    console.log(times);
    assert.ok(place > 0, `nothing to scroll, so the place was not tried; ${times}`);
    assert.deepEqual(lost, [], times);
    return times;
  } finally {
    // For the steps after, also when this one fails.
    await restart();
    await onBoard();
  }
});
await step('06-a-hub-that-is-away-comes-back-by-itself', async () => {
  // Hub a is opened last, and then is away at the next start.
  if ((await page('return location.hostname')) === '127.0.0.1') await toHubs();
  await openHub('demo-a');
  await onBoard();
  hubs('stop', 'a');
  try {
    await restart();
    await until(`return document.getElementById('wait-address')?.textContent.includes('open last time') && !!document.querySelector('#others li')`, 'no waiting screen at the start');
    await said('could not be reached');
    await picture('start-with-the-last-hub-away');
  } finally {
    hubs('start', 'a');
  }
  await onBoard('it did not come back', 90000);
});
// The hub must be gone before the way back, so that it is found away before the board's page is
// there: the app's own page is still up then, and must not be taken for a board that holds words.
await step('06b-the-open-hub-away-waits-and-goes-back-to-the-kept-board', async () => {
  const words = 'Kept while the hub is away';
  await (await driver.$('textarea')).setValue(words);
  const origin = await page('return location.origin');
  await page('document.activeElement.blur()');
  await toHubs();
  hubs('stop', 'a');
  try {
    await click('#back');
    await until(`return document.getElementById('wait-title')?.textContent === 'demo-a is not answering' && !!document.querySelector('#others li')`, 'no waiting screen');
    await picture('waiting');
  } finally {
    hubs('start', 'a');
  }
  await onBoard('it did not go back', 90000);
  // The same port: gone back to, not opened anew.
  assert.equal(await page('return location.origin'), origin);
  // The board's frame is there before its fields are. One that stays away or empty fails here.
  await until(`return !!document.querySelector('textarea')?.value`, 'no words in the field, or no field');
  assert.equal(await page(`return document.querySelector('textarea').value`), words);
});
// No way back here, so no look at the hub either: the page itself is what tells.
await step('06b2-a-board-that-loads-as-bare-text-goes-to-the-waiting-screen', async () => {
  const origin = await page('return location.origin');
  hubs('stop', 'a');
  try {
    await page('setTimeout(() => location.reload(), 250)');
    await until(`return document.getElementById('wait-title')?.textContent === 'demo-a is not answering' && !!document.querySelector('#others li')`, 'no waiting screen');
  } finally {
    hubs('start', 'a');
  }
  await onBoard('it did not go back', 90000);
  assert.equal(await page('return location.origin'), origin);
});
await step('06c-a-lost-port-reopens-from-the-list', async () => {
  const origin = await page('return location.origin');
  await page(`location.assign('/__app/debug/lose-port')`);
  await sleep(2000);
  await toHubs();
  await click('#back');
  await until(`return location.hostname === '127.0.0.1' && location.origin !== ${JSON.stringify(origin)} && document.body.innerText.includes('Inbox')`, 'the board did not come back on a new port');
});
await step('06d-words-in-the-page-alone-are-asked-about-over-the-board', async () => {
  // A field no storage follows, as a hub of another version may have.
  await page(`const field = document.createElement('textarea'); field.id = 'kept-nowhere'; field.value = 'Kept nowhere'; document.body.append(field)`);
  const press = async name => {
    await driver.switchContext('NATIVE_APP');
    try {
      await (await driver.$(STRIP)).click();
      const words = await driver.$(isIos ? '-ios predicate string:type == "XCUIElementTypeStaticText" AND label CONTAINS "Unsent words on this page will be lost"' : 'android=new UiSelector().textContains("Unsent words on this page will be lost")');
      await words.waitForDisplayed({timeout: 20000});
      await driver.saveScreenshot(`${out}/pic-question-over-the-board.png`);
      await (await driver.$(isIos ? button(`== "${name}"`) : `android=new UiSelector().textMatches("(?i)${name}")`)).click();
    } finally {
      await inWeb();
    }
  };
  await press('Stay');
  await sleep(1000);
  assert.ok(await page(`return location.hostname === '127.0.0.1' && !!document.getElementById('kept-nowhere')`), 'Stay left the board');
  await press('Go');
  await onScreen('home');
  await click('#back');
  await onBoard();
});
await step('07-after-the-background', async () => {
  await driver.switchContext('NATIVE_APP');
  await driver.execute('mobile: backgroundApp', {seconds: 30});
  await sleep(3000);
  await inWeb();
  await onBoard('no board after the background');
  const status = await awaited(`return (await fetch('/board')).status;`);
  assert.equal(status, 200);
});
await step('07b-unsent-words-are-asked-about-before-another-hub', async () => {
  await (await driver.$('textarea')).setValue('Not sent yet');
  await page('document.activeElement.blur()');
  await toHubs();
  await openHub('demo-b');
  await onScreen('ask');
  assert.match(await page(`return document.getElementById('ask-words').textContent`), /^Unsent words on demo-a will be lost/);
  await picture('question-before-another-hub');
  await click('#stay');
  await onScreen('home');
  await click('#back');
  await onBoard();
});
await step('08-a-removed-phone-is-told', async () => {
  // From the list: a board that is up leaves by itself, which is the next step.
  await toHubs();
  hubs('remove', 'a', 'e2e');
  await openHub('demo-a');
  await said('does not let this phone in');
});
await step('08b-a-phone-removed-with-the-board-open-is-told-on-the-apps-page', async () => {
  if (await page(`return document.getElementById('wait')?.hidden === false`)) {
    // The list is drawn anew a moment after its screen is up, and that hides the pairing form.
    await page(`document.getElementById('list').replaceChildren(); document.getElementById('cancel-wait').click()`);
    await until(`return document.getElementById('home')?.hidden === false && !!document.querySelector('#list li')`, 'the list never came');
  } else await toHubs();
  await pair('a');
  hubs('remove', 'a', 'e2e');
  const since = Date.now();
  // Nothing is pressed.
  await onScreen('wait');
  await said('does not let this phone in');
  const took = Date.now() - since;
  await picture('refused');
  // It keeps trying, and stays there while it is refused.
  await sleep(5000);
  await onScreen('wait');
  await said('does not let this phone in');
  return `told after ${took} ms`;
});
await step('09-a-lost-port-comes-back-after-the-background', async () => {
  // Step 08b left the app waiting for the hub that refused it.
  if (await page(`return document.getElementById('wait')?.hidden === false`)) {
    await click('#cancel-wait');
    await onScreen('home');
  } else await toHubs();
  await openHub('demo-b');
  await onBoard();
  const before = await page('return location.origin');
  await page(`location.assign('/__app/debug/lose-port')`);
  await sleep(2000);
  // Nothing but the app's return to the foreground opens a board on a new port.
  assert.equal(await page('return location.origin'), before);
  await driver.switchContext('NATIVE_APP');
  await driver.execute('mobile: backgroundApp', {seconds: 5});
  await sleep(5000);
  await inWeb();
  await until(`return location.hostname === '127.0.0.1' && location.origin !== ${JSON.stringify(before)} && document.body.innerText.includes('Inbox')`, 'the board did not come back on a new port');
});
await step('10-forget-drops-the-connection-and-the-cookie', async () => {
  await toHubs();
  const cookies = () => awaited(`return await window.__TAURI_INTERNALS__.invoke('launch_cookies');`);
  // The count sees the cookie of the board just left, or a count of none would say nothing.
  assert.ok((await cookies()) >= 1, 'no launch cookie is seen');
  await click('#edit');
  await page(`const row = [...document.querySelectorAll('#list li')].find(li => li.textContent.startsWith('demo-b')); row.lastChild.click(); row.lastChild.click();`);
  await driver.waitUntil(async () => (await listed()).length === 1, {timeout: 30000, timeoutMsg: 'still listed'});
  await driver.waitUntil(async () => (await cookies()) === 0, {timeout: 30000, timeoutMsg: 'the cookie is still there'});
});

await step('11-a-late-refusal-of-the-hub-just-left-moves-nothing', async () => {
  // Hub a paired again through a relay that can hold its answers back.
  let held = 0;
  // When each connection began and its end reached the phone: one begun after the removal, a refusal.
  const ended = [];
  const relay = net.createServer(phone => {
    const hub = net.connect(17720, '127.0.0.1');
    const began = Date.now();
    const later = act => setTimeout(act, held);
    phone.on('data', data => hub.write(data));
    phone.on('end', () => hub.end());
    hub.on('data', data => later(() => phone.write(data)));
    hub.on('end', () => later(() => (ended.push({began, at: Date.now()}), phone.end())));
    for (const socket of [phone, hub]) socket.on('error', () => (phone.destroy(), hub.destroy()));
  });
  await new Promise(done => relay.listen(17730, '127.0.0.1', done));
  try {
    await pair('b');
    await toHubs();
    await pair('a', link => link.replace(/(:|%3A)17720/, '$117730'));
    await toHubs();
    await sleep(2000);
    // A refusal is believed after four, each two held answers, with half a second between.
    held = 2000;
    const believed = 4 * 2 * held + 3 * 500;
    hubs('remove', 'a', 'e2e');
    const since = Date.now();
    // From then on the refusal may be believed, and a press tries nothing.
    const late = () => Date.now() - since >= believed;
    const tooLate = found => `the test was late: ${Date.now() - since} ms after the way back, the refusal may have come before the strip was pressed${found}`;
    const early = () => assert.ok(!late(), tooLate(''));
    // The press answers first, the navigation begins 250 ms later: a driver command that sees it
    // begin waits for the board's load, which the relay holds back until past the refusal.
    await page(`const b = document.querySelector('#back'); if (!b) throw new Error('no #back to press'); setTimeout(() => b.click(), 250);`);
    console.log(`step 11: the press on #back answered after ${Date.now() - since} ms`);
    await driver.switchContext('NATIVE_APP');
    console.log(`step 11: the next driver command answered ${Date.now() - since} ms after the press`);
    try {
      early();
      try {
        const strip = await driver.$(STRIP);
        await strip.waitForDisplayed({timeout: 5000});
        await strip.click();
      } catch (e) {
        // In good time, a strip that is missing is the app's fault and keeps its own words.
        if (!late()) throw e;
        throw new Error(tooLate(`: ${e.message}`), {cause: e});
      }
      early();
      // A page that did not say is asked about.
      const go = await driver.$(isIos ? button('== "Go"') : 'android=new UiSelector().textMatches("(?i)go")');
      // Once the list is there, no question is waited for: the look ends then, not after 2 s.
      const listShown = async () => {
        await inWeb();
        try {
          return await page(`return document.getElementById('home')?.hidden === false`).catch(() => false);
        } finally {
          await driver.switchContext('NATIVE_APP');
        }
      };
      const deadline = Date.now() + 2000;
      let asked = false;
      for (;;) {
        if (await go.isDisplayed().catch(() => false)) {
          asked = true;
          break;
        }
        if (Date.now() >= deadline || (await listShown())) break;
        await sleep(200);
      }
      if (asked) await go.click();
    } finally {
      await inWeb();
    }
    await onScreen('home');
    await openHub('demo-b');
    await sleep(500);
    if (await page(`return document.getElementById('ask')?.hidden === false`)) await click('#switch');
    await onBoard();
    const took = Date.now() - since;
    assert.ok(took < believed, `hub b was not up before the refusal came: ${took} ms`);
    const origin = await page('return location.origin');
    await sleep(believed - took + 8000);
    // The proof that there was a late refusal at all: four ends, the last with hub b's board up.
    const refusals = ended.filter(e => e.began >= since).map(e => e.at - since);
    assert.ok(refusals.length >= 4 && refusals.at(-1) > took, `no late refusal: ends after ${refusals.join(' ')} ms, hub b up after ${took} ms`);
    assert.equal(await page('return location.origin'), origin);
    assert.ok(await page(`return document.body.innerText.includes('Inbox')`), 'the board of hub b is gone');
    await driver.switchContext('NATIVE_APP');
    try {
      assert.ok(await (await driver.$(isIos ? button('== "demo-b, switch hub"') : 'android=new UiSelector().textStartsWith("demo-b")')).isDisplayed(), 'the strip does not name hub b');
    } finally {
      await inWeb();
    }
    return `hub b up after ${took} ms, refusals after ${refusals.join(' ')} ms`;
  } finally {
    held = 0;
    relay.close();
    relay.unref();
  }
});

await driver.deleteSession();
console.log(JSON.stringify(results, null, 2));
process.exitCode = results.every(r => r.ok) ? 0 : 1;
