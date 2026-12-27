// A pane's composer and read-back (#1465) in a real browser, against a fake hub whose pane socket is
// played here. Invented content.
import assert from 'node:assert/strict';
import {test} from 'node:test';
import type {Page, WebSocketRoute} from 'playwright';
import {arrived} from './fakeHub.ts';
import {BOARD} from './fixture.ts';
import {fakeHub} from './harness.ts';

const seat = {agent: 'agent:studio/acme/coordinator', role: 'root-coordinator', domain: null, host: 'studio', life: 'a', state: 'idle', reason: null};
let panes = [seat];
/** `[hub] pane_message_field`, off where a test says nothing else of it (#2093). */
let hasSetting = true;
const hub = fakeHub(path => (path === '/board' ? {...BOARD, ...(hasSetting && {pane_message_field: true})} : path === '/board/panes' ? {panes} : undefined));

const DESK = {viewport: {width: 1440, height: 900}};
const PHONE = {viewport: {width: 390, height: 844}, hasTouch: true, isMobile: true};
const HISTORY = Array.from({length: 200}, (_, i) => `history line ${i + 1}`).join('\n');
const LONG = `${'wide '.repeat(40)}end`;

const frame = (words: string) => JSON.stringify({type: 'terminal.frame', width: 120, height: 30, bytes: Buffer.from(`\x1b[1;1H\x1b[2K${words}`).toString('base64')});

type Said = {type: string; n?: number; text?: string; files?: string[]; anyway?: boolean; key?: string; lines?: number};
type Answer = 'typed' | 'refused' | 'blocked' | 'silent';

/** The panes, with each socket played here. `answer` is what the hub does with a composed message. */
async function open(page: Page, options: {composes?: boolean; isReadOnly?: boolean; history?: () => string; newline?: string} = {}) {
  const pane = {
    said: [] as Said[],
    answer: 'typed' as Answer,
    isHistoryRefused: false,
    sockets: 0,
    send: (_: object | string) => {},
    close: () => {},
    sent: () => pane.said.filter(m => m.type === 'send'),
    asked: () => pane.said.filter(m => m.type === 'history').length,
  };
  await page.routeWebSocket(/\/board\/pane\?/, (route: WebSocketRoute) => {
    pane.sockets++;
    pane.send = message => route.send(typeof message === 'string' ? message : JSON.stringify(message));
    pane.close = () => void route.close();
    route.onMessage(data => {
      const message = JSON.parse(String(data)) as Said;
      pane.said.push(message);
      if (message.type === 'probe') return pane.send({type: 'probed', n: message.n});
      if (message.type === 'history' && pane.isHistoryRefused) return pane.send({type: 'refused', reason: 'herdr could not read the pane'});
      if (message.type === 'history') return pane.send({type: 'history', text: (options.history ?? (() => `${HISTORY}\n${LONG}`))()});
      if (message.type === 'send' && pane.answer !== 'typed') {
        if (pane.answer !== 'silent') pane.send({type: 'refused', n: message.n, reason: pane.answer === 'blocked' ? 'the agent waits at a prompt' : 'the agent left the pane', ...(pane.answer === 'blocked' && {blocked: true})});
        return;
      }
      if (message.type === 'file' && pane.answer === 'silent') return;
      if (message.n) pane.send({type: 'typed', n: message.n});
    });
    if (options.isReadOnly) pane.send({type: 'reads'});
    pane.send({type: 'answers'});
    if (options.composes !== false) pane.send({type: 'composes'});
    if (options.newline) pane.send({type: 'newline', text: options.newline});
    pane.send(frame('live screen'));
  });
  await page.reload();
  await page.evaluate(() => void (location.hash = 'panes/coordinator'));
  // A phone's Read view hides it.
  await page.getByText('live screen').waitFor({state: 'attached'});
  return pane;
}

const field = (page: Page) => page.getByRole('textbox', {name: 'Message to the agent'});
const send = (page: Page) => page.getByRole('button', {name: 'Send', exact: true});
const emptied = (page: Page) => page.waitForFunction(() => (document.querySelector('[data-composer] textarea') as HTMLTextAreaElement).value === '');
const test1440 = (name: string, run: (page: Page) => Promise<void>) => test(name, () => hub.open('#tab=kanban&token=good', DESK, run));
const test390 = (name: string, run: (page: Page) => Promise<void>) => test(name, () => hub.open('#tab=kanban&token=good', PHONE, run));

test1440('Enter sends one message, Shift+Enter is a new line, a composing Enter sends nothing', async page => {
  const pane = await open(page);
  await field(page).click();
  await page.keyboard.type('first');
  await page.keyboard.press('Shift+Enter');
  await page.keyboard.type('second');
  await field(page).dispatchEvent('keydown', {key: 'Enter', isComposing: true});
  await field(page).dispatchEvent('keydown', {key: 'Enter', keyCode: 229});
  assert.deepEqual(pane.sent(), []);
  await page.keyboard.press('Enter');
  await emptied(page);
  assert.deepEqual(pane.said.filter(m => m.type !== 'probe').map(({n, ...rest}) => rest), [{type: 'send', text: 'first\nsecond', files: []}]);
  // ↑ brings it back, ↓ leaves the field empty again.
  await page.keyboard.press('ArrowUp');
  assert.equal(await field(page).inputValue(), 'first\nsecond');
  await page.keyboard.press('ArrowDown');
  assert.equal(await field(page).inputValue(), '');
});

test1440('a refused or unconfirmed message stays with its reason, over a lost socket and a reload', async page => {
  const pane = await open(page);
  pane.answer = 'refused';
  await field(page).fill('keep me');
  await field(page).press('Enter');
  await page.getByText('Not sent: the agent left the pane.').waitFor();
  assert.equal(await field(page).inputValue(), 'keep me');

  pane.answer = 'silent';
  await field(page).press('Enter');
  await arrived(pane.said, 2);
  assert.ok(await send(page).isDisabled(), 'one at a time');
  pane.close();
  await page.getByText('Not confirmed as sent').waitFor();
  assert.equal(await field(page).inputValue(), 'keep me');
  await page.clock.runFor(2000);
  // Astryx says a disabled button with `aria-disabled` and keeps it in the tab order (0.7.12).
  await page.waitForFunction(() => !document.querySelector('[aria-label="Send"]')?.matches('[disabled], [aria-disabled="true"]'));
  assert.equal(pane.sockets, 2);
  assert.equal(pane.sent().length, 2, 'nothing is sent again by itself');

  // A reload with one on its way does not know how it ended.
  await field(page).press('Enter');
  await arrived(pane.said, 3);
  const after = await open(page);
  await page.getByText('Not confirmed as sent').waitFor();
  assert.equal(await field(page).inputValue(), 'keep me');
  assert.deepEqual(after.sent(), []);
});

test1440('while the agent waits at a prompt Enter does not send, its keys do, and the person may send anyway', async page => {
  panes = [{...seat, state: 'blocked'}];
  try {
    const pane = await open(page);
    await field(page).fill('later');
    await field(page).press('Enter');
    await page.getByText('The agent waits at a prompt').waitFor();
    assert.deepEqual(pane.sent(), []);
    for (const name of ['1', '2', '3', '↑', '↓', 'Enter', 'Esc']) await page.locator('[data-at-prompt]').getByRole('button', {name, exact: true}).click();
    await arrived(pane.said, 7);
    assert.deepEqual(pane.said.map(m => m.key ?? m.text), ['1', '2', '3', 'up', 'down', '\r', '\x1b']);
    await page.getByRole('button', {name: 'Send text anyway'}).click();
    await emptied(page);
    assert.equal(pane.sent()[0].anyway, true);
  } finally {
    panes = [seat];
  }
});

test1440('the hub may know of a prompt before the page does', async page => {
  const pane = await open(page);
  pane.answer = 'blocked';
  await field(page).fill('later');
  await field(page).press('Enter');
  await page.getByRole('button', {name: 'Send text anyway'}).waitFor();
  assert.equal(await field(page).inputValue(), 'later');
  pane.answer = 'typed';
  await page.getByRole('button', {name: 'Send text anyway'}).click();
  await emptied(page);
  assert.deepEqual(pane.sent().map(m => m.anyway), [undefined, true]);
});

test1440('a file goes with the message, not into the terminal', async page => {
  await page.route('**/files?name=*', route => route.fulfill({json: {file: 'f.png', marker: '[file "n.png" af:f.png]'}}));
  const pane = await open(page);
  await field(page).evaluate(area => {
    const data = new DataTransfer();
    data.items.add(new File(['bytes'], 'n.png', {type: 'text/plain'}));
    area.dispatchEvent(new ClipboardEvent('paste', {clipboardData: data, bubbles: true, cancelable: true}));
  });
  await page.locator('[data-composer] [data-attached="done"]').waitFor();
  await field(page).fill('see this');
  await field(page).press('Enter');
  await emptied(page);
  assert.deepEqual(pane.said.map(({n, ...rest}) => rest), [{type: 'send', text: 'see this', files: ['f.png']}]);
  assert.equal(await page.locator('[data-composer] [data-attached]').count(), 0);
});

test1440('the terminal keeps its keys and the focus; Alt+I goes to the composer', async page => {
  const pane = await open(page);
  await page.locator('[data-pane]').click();
  await page.keyboard.type('ab');
  await page.keyboard.press('Enter');
  await page.keyboard.press('ArrowUp');
  await page.keyboard.press('Control+c');
  await arrived(pane.said, 5);
  assert.deepEqual(pane.said.map(m => m.key ?? m.text), ['a', 'b', '\r', 'up', '\x03']);
  await page.keyboard.press('Alt+i');
  await page.keyboard.type('x');
  assert.equal(await field(page).inputValue(), 'x');
  assert.equal(pane.said.length, 5, 'nothing of it went to the pane');
});

test1440('a hub that does not take a composed message gets no composer, and Alt+I stays the program’s', async page => {
  const pane = await open(page, {composes: false});
  assert.equal(await page.locator('[data-composer]').count(), 0);
  await page.locator('[data-pane]').click();
  await page.keyboard.press('Alt+i');
  await arrived(pane.said, 1);
  assert.equal(pane.said[0].text, '\x1bi');
});

test1440('scrolling up at the top reads back; new output is said and the view stays; find, and back', async page => {
  const pane = await open(page);
  await page.locator('[data-pane]').hover();
  await page.mouse.wheel(0, -200);
  await page.getByText('Reading back').waitFor();
  await page.getByText('history line 200').waitFor();
  const top = () => page.locator('[data-read]').evaluate(node => node.parentElement!.scrollTop);
  await page.locator('[data-read]').hover();
  await page.mouse.wheel(0, -600);
  await page.waitForTimeout(200);
  const at = await top();
  pane.send(frame('more'));
  await page.getByRole('button', {name: 'New output'}).waitFor();
  assert.equal(await top(), at);
  assert.equal(pane.asked(), 1, 'read once');

  await page.keyboard.press('Control+f');
  await page.getByRole('textbox', {name: 'Find'}).fill('history line 7');
  await page.keyboard.press('Enter');
  await page.waitForFunction(was => document.querySelector('[data-read]')!.parentElement!.scrollTop !== was, at);
  await page.keyboard.press('Escape');
  await page.getByRole('textbox', {name: 'Find'}).waitFor({state: 'detached'});

  await page.getByRole('button', {name: 'Jump to live'}).click();
  await page.getByText('Reading back').waitFor({state: 'detached'});
  await page.getByText('more').waitFor();
  // By key too, from the terminal.
  await page.keyboard.press('Alt+u');
  await page.getByText('Reading back').waitFor();
  await page.keyboard.press('Alt+u');
  await page.getByText('Reading back').waitFor({state: 'detached'});
  assert.ok(!pane.said.some(m => m.type === 'text'), 'nothing of it went to the pane');
});

test1440('a pane that is only read has a composer and nothing to read back', async page => {
  const pane = await open(page, {isReadOnly: true});
  await field(page).waitFor();
  await page.locator('[data-pane]').hover();
  await page.mouse.wheel(0, -200);
  await page.waitForTimeout(300);
  assert.equal(pane.asked(), 0);
  await page.getByText('The screen is read about once a second.').waitFor();
});

test390('a phone reads the output wrapped, brought up to date no more often than its limit, and can see the screen', async page => {
  let lines = `${HISTORY}\n${LONG}`;
  const pane = await open(page, {history: () => lines});
  await page.getByText('history line 200').waitFor();
  const read = page.locator('[data-read]');
  assert.equal(await read.locator('.xterm-rows').evaluate(node => getComputedStyle(node).fontSize), '13px');
  assert.ok(await read.evaluate(node => node.parentElement!.scrollWidth <= node.parentElement!.clientWidth + 1), 'wrapped');
  const from = pane.asked();
  lines += '\nfresh';
  for (let i = 0; i < 20; i++) pane.send(frame(`tick ${i}`));
  await page.clock.runFor(2500);
  await read.getByText('fresh').waitFor();
  assert.ok(pane.asked() - from <= 2, `${pane.asked() - from} reads for 20 frames`);
  // Enter is a new line here; the button sends.
  await field(page).fill('one');
  await field(page).press('Enter');
  assert.deepEqual(pane.sent(), []);
  await send(page).tap();
  await emptied(page);
  assert.equal(pane.sent()[0].text, 'one');
  await page.getByRole('radio', {name: 'Screen', exact: true}).tap();
  await read.waitFor({state: 'detached'});
  await page.getByText('tick 19').waitFor();
});

test390('a phone’s key row has the digits and Enter while the agent waits at a prompt', async page => {
  panes = [{...seat, state: 'blocked'}];
  try {
    const pane = await open(page);
    for (const name of ['1', '2', '3', 'Enter']) await page.getByRole('button', {name, exact: true}).tap();
    await arrived(pane.said.filter(m => m.type === 'text') as unknown[], 0);
    await page.waitForTimeout(200);
    assert.deepEqual(pane.said.filter(m => m.type === 'text').map(m => m.text), ['1', '2', '3', '\r']);
  } finally {
    panes = [seat];
  }
});

test1440('each agent has its own draft, and a split has one composer, of the focused pane', async page => {
  panes = [seat, {...seat, agent: 'agent:studio/acme/a-lead', role: 'domain-lead'}];
  try {
    const sockets = new Map<string, Said[]>();
    await open(page);
    await page.unrouteAll();
    await page.routeWebSocket(/\/board\/pane\?/, (route: WebSocketRoute) => {
      const name = new URL(route.url()).searchParams.get('agent')!.split('/').at(-1)!;
      const said: Said[] = [];
      sockets.set(name, said);
      route.onMessage(data => {
        const message = JSON.parse(String(data)) as Said;
        said.push(message);
        if (message.n) route.send(JSON.stringify({type: 'typed', n: message.n}));
      });
      for (const type of ['answers', 'composes']) route.send(JSON.stringify({type}));
      route.send(frame(`screen of ${name}`));
    });
    await page.reload();
    await page.getByText('screen of coordinator').waitFor();
    await field(page).fill('for the coordinator');
    await page.getByRole('link', {name: /a-lead/}).click();
    await page.getByText('screen of a-lead').waitFor();
    assert.equal(await field(page).inputValue(), '');
    await page.locator('[data-pane]').click();
    await page.keyboard.press('Alt+d');
    await page.getByText('screen of coordinator').waitFor();
    assert.equal(await page.locator('[data-composer]').count(), 1);
    await page.waitForFunction(() => (document.querySelector('[data-composer] textarea') as HTMLTextAreaElement | null)?.value === 'for the coordinator');
    await field(page).press('Enter');
    await emptied(page);
    assert.equal(sockets.get('coordinator')!.filter(m => m.type === 'send').length, 1);
    assert.equal(sockets.get('a-lead')!.filter(m => m.type === 'send').length, 0);
  } finally {
    panes = [seat];
  }
});

/** What the pane was typed, in order. */
const typedOf = (said: Said[]) => said.filter(m => m.type === 'text' || m.type === 'key').map(m => m.text ?? m.key).join('');
const reading = (page: Page) => page.getByText('Reading back');
const live = (page: Page) => reading(page).waitFor({state: 'detached'});

test1440('a touch of the wheel opens nothing; a real scroll does, but not while keys are being typed', async page => {
  const pane = await open(page);
  await page.locator('[data-pane]').click();
  await page.mouse.wheel(0, -1);
  await page.mouse.wheel(0, -20);
  await page.waitForTimeout(300);
  assert.equal(pane.asked(), 0);
  // Summed, as a finger's drag is.
  await page.clock.runFor(1000);
  await page.mouse.wheel(0, -35);
  await page.mouse.wheel(0, -35);
  await reading(page).waitFor();
  await page.getByRole('button', {name: 'Jump to live'}).click();
  await page.keyboard.type('g');
  await page.mouse.wheel(0, -200);
  await page.waitForTimeout(300);
  assert.equal(pane.asked(), 1, 'a scroll while typing is an accident');
});

for (const [how, read] of [
  ['the wheel', async (page: Page) => void (await page.mouse.wheel(0, -200))],
  ['History', (page: Page) => page.getByRole('button', {name: 'History'}).click()],
  ['Alt+U', (page: Page) => page.keyboard.press('Alt+u')],
] as const) {
  test1440(`typing after ${how} goes back to live and into the pane, never to the board`, async page => {
    const pane = await open(page);
    await page.locator('[data-pane]').click();
    await read(page);
    await reading(page).waitFor();
    await page.getByText('history line 200').waitFor();
    await page.keyboard.type('git');
    await live(page);
    await arrived(pane.said, 4);
    assert.equal(typedOf(pane.said), 'git');
    assert.equal(await page.evaluate(() => location.hash), '#panes/coordinator');
  });
}

test1440('typing after a click in what is read back, or after Find, goes to the pane too', async page => {
  const pane = await open(page);
  await page.locator('[data-pane]').click();
  await page.keyboard.press('Alt+u');
  await page.getByText('history line 200').waitFor();
  await page.locator('[data-read] .xterm-screen').click();
  await page.keyboard.type('g');
  await live(page);
  await page.keyboard.press('Alt+u');
  await page.getByText('history line 200').waitFor();
  await page.keyboard.press('Control+f');
  await page.getByRole('textbox', {name: 'Find'}).press('Escape');
  await page.keyboard.type('i');
  await live(page);
  await page.keyboard.type('t');
  await page.waitForTimeout(200);
  assert.equal(typedOf(pane.said), 'git');
  assert.equal(await page.evaluate(() => location.hash), '#panes/coordinator');
});

const hide = (page: Page, state: 'hidden' | 'visible') =>
  page.evaluate(state => {
    Object.defineProperty(document, 'visibilityState', {configurable: true, get: () => state});
    document.dispatchEvent(new Event('visibilitychange'));
  }, state);

test390('a phone’s Read asks for a short history, none while the page is hidden, and one on return', async page => {
  const pane = await open(page);
  await page.getByText('history line 200').waitFor();
  assert.equal(pane.said.find(m => m.type === 'history')!.lines, 200);
  await page.clock.runFor(3000);
  await hide(page, 'hidden');
  const from = pane.asked();
  for (let i = 0; i < 3; i++) {
    pane.send(frame(`tick ${i}`));
    await page.waitForTimeout(100);
    await page.clock.runFor(2500);
  }
  assert.equal(pane.asked(), from);
  await hide(page, 'visible');
  await page.clock.runFor(100);
  await page.waitForTimeout(200);
  assert.equal(pane.asked(), from + 1);
  // The whole of it is the exact screen's, dragged back.
  await page.getByRole('radio', {name: 'Screen', exact: true}).tap();
  await page.clock.runFor(3000);
  await page.keyboard.press('Alt+u');
  await reading(page).waitFor();
  assert.equal(pane.said.filter(m => m.type === 'history').at(-1)!.lines, undefined);
});

test390('leaving Read with its next one on the way opens no read-back', async page => {
  const pane = await open(page);
  await page.getByText('history line 200').waitFor();
  pane.send(frame('tick'));
  await page.waitForTimeout(100);
  await page.getByRole('radio', {name: 'Screen', exact: true}).tap();
  await page.clock.runFor(3000);
  await page.waitForTimeout(200);
  assert.equal(await reading(page).count(), 0);
});

for (const [who, first] of [['the page saw', 'blocked'], ['only the hub knew of', 'idle']] as const) {
  test1440(`the note of a prompt ${who} goes when the agent works again, and the draft stays`, async page => {
    panes = [{...seat, state: first}];
    try {
      const pane = await open(page);
      pane.answer = 'blocked';
      await field(page).fill('later');
      await field(page).press('Enter');
      await page.getByText('The agent waits at a prompt, so your message is not sent.').waitFor();
      panes = [{...seat, state: 'working'}];
      await page.clock.runFor(8000);
      await page.locator('[data-at-prompt]').waitFor({state: 'detached'});
      assert.equal(await field(page).inputValue(), 'later');
    } finally {
      panes = [seat];
    }
  });
}

test1440('at a prompt with nothing written there is no message to speak of', async page => {
  panes = [{...seat, state: 'blocked'}];
  try {
    await open(page);
    await page.getByText('The agent waits at a prompt.', {exact: true}).waitFor();
    assert.equal(await page.getByRole('button', {name: 'Send text anyway'}).count(), 0);
  } finally {
    panes = [seat];
  }
});

test390('a refused history read does not have the next answer taken for the wrong view', async page => {
  const pane = await open(page, {history: () => `${HISTORY}`});
  await page.getByText('history line 200').waitFor();
  // The hub cannot read the pane this once.
  pane.isHistoryRefused = true;
  pane.send(frame('tick'));
  await page.clock.runFor(2500);
  await page.getByText('herdr could not read the pane').waitFor();
  pane.isHistoryRefused = false;
  await page.getByRole('radio', {name: 'Screen', exact: true}).tap();
  await page.clock.runFor(2500);
  await page.keyboard.press('Alt+u');
  await reading(page).waitFor();
});

/** A page with the fleet's setting at its default. */
const off = (name: string, at: typeof DESK | typeof PHONE, run: (page: Page) => Promise<void>) =>
  test(name, () => {
    hasSetting = false;
    return hub.open('#tab=kanban&token=good', at, run).finally(() => (hasSetting = true));
  });
const terminal = (page: Page) => page.locator('[data-pane]').click();
const listed = async (page: Page) => {
  await page.keyboard.press('Alt+/');
  await page.getByRole('dialog', {name: 'Keyboard shortcuts'}).getByText('Focus the terminal').waitFor();
  return page.getByText('Focus the composer').count();
};

off('a computer has no message field by default: no shortcut, no line in the list, and the terminal is taller', DESK, async page => {
  const pane = await open(page);
  const height = () => page.locator('[data-pane]').evaluate(node => node.parentElement!.clientHeight);
  assert.equal(await page.locator('[data-composer]').count(), 0);
  const without = await height();
  await terminal(page);
  await page.keyboard.press('Alt+i');
  await arrived(pane.said, 1);
  assert.equal(pane.said[0].text, '\x1bi', 'the chord is the program’s');
  assert.equal(await listed(page), 0);
  await page.keyboard.press('Escape');
  hasSetting = true;
  await open(page);
  await field(page).waitFor();
  assert.ok((await height()) < without);
  await terminal(page);
  assert.equal(await listed(page), 1);
});

off('a phone has the message field with the setting off', PHONE, async page => {
  await open(page);
  await field(page).waitFor();
});

off('a wide touch screen without a mouse has the message field with the setting off', {viewport: {width: 1024, height: 768}, hasTouch: true, isMobile: true}, async page => {
  await open(page);
  await field(page).waitFor();
});

test1440('a message left in a field the setting took away is offered once, to paste with no Enter', async page => {
  await open(page);
  await field(page).fill('half a\nthought');
  hasSetting = false;
  try {
    const pane = await open(page);
    const kept = page.locator('[data-kept]');
    await kept.getByText('Not sent from the message field: “half a').waitFor();
    await kept.getByRole('button', {name: 'Paste'}).click();
    await kept.waitFor({state: 'detached'});
    assert.deepEqual(pane.said.map(({n, ...rest}) => rest), [{type: 'paste', text: 'half a\rthought'}]);
    await open(page);
    assert.equal(await page.locator('[data-kept]').count(), 0);
  } finally {
    hasSetting = true;
  }
});

test1440('a kept message with a file is not pasted again while one part is on its way (#2714)', async page => {
  await page.route(/\/files\?name=/, route => route.fulfill({json: {file: 'f.txt', name: 'a.txt', marker: 'm'}}));
  await open(page);
  await page.locator('[data-pane-view] input[type=file]').setInputFiles({name: 'a.txt', mimeType: 'text/plain', buffer: Buffer.from('a')});
  await page.locator('[data-attached="done"]').waitFor();
  await field(page).fill('with a file');
  hasSetting = false;
  try {
    const pane = await open(page);
    pane.answer = 'silent';
    const kept = page.locator('[data-kept]');
    await kept.getByRole('button', {name: 'Paste'}).click();
    await arrived(pane.said, 2);
    // The text is confirmed, the file is not.
    await kept.getByText('“with a file”').waitFor({state: 'detached'});
    assert.ok(await kept.getByRole('button', {name: 'Paste'}).isDisabled());
    assert.ok(await kept.getByRole('button', {name: 'Discard'}).isDisabled());
    pane.send({type: 'typed', n: pane.said.find(m => m.type === 'file')!.n});
    await kept.waitFor({state: 'detached'});
  } finally {
    hasSetting = true;
  }
});

test1440('a message another tab has on its way does not hold this field (#2714)', async page => {
  await open(page);
  await field(page).fill('mine');
  await page.evaluate(() => {
    const key = 'agent-fleet-inbox-cards';
    const was = localStorage.getItem(key)!;
    const cards = JSON.parse(was) as Record<string, object>;
    for (const id of Object.keys(cards)) cards[id] = {draft: 'from the other tab', send: {at: 'sending'}};
    localStorage.setItem(key, JSON.stringify(cards));
    window.dispatchEvent(new StorageEvent('storage', {key, oldValue: was, newValue: JSON.stringify(cards)}));
  });
  assert.equal(await field(page).inputValue(), 'from the other tab');
  assert.ok(await send(page).isEnabled());
});

test1440('a kept message can be thrown away, and nothing of it goes to the pane', async page => {
  await open(page);
  await field(page).fill('never mind');
  hasSetting = false;
  try {
    const pane = await open(page);
    await page.locator('[data-kept]').getByRole('button', {name: 'Discard'}).click();
    await page.locator('[data-kept]').waitFor({state: 'detached'});
    assert.deepEqual(pane.said, []);
  } finally {
    hasSetting = true;
  }
});

test1440('Shift+Enter in the terminal types what the hub says makes a new line, also from what is read back', async page => {
  const pane = await open(page, {newline: '\x1b\r'});
  await terminal(page);
  await page.keyboard.press('Shift+Enter');
  await page.keyboard.press('Enter');
  await arrived(pane.said, 2);
  assert.deepEqual(pane.said.map(m => m.text), ['\x1b\r', '\r']);
  await page.keyboard.press('Alt+u');
  await page.getByText('history line 200').waitFor();
  await page.locator('[data-read] textarea').focus();
  await page.keyboard.press('Shift+Enter');
  await arrived(pane.said, 4);
  assert.equal(pane.said.at(-1)!.text, '\x1b\r');
});

test1440('Shift+Enter is the terminal’s own Enter where the hub says nothing of a new line', async page => {
  const pane = await open(page);
  await terminal(page);
  await page.keyboard.press('Shift+Enter');
  await arrived(pane.said, 1);
  await page.waitForTimeout(200);
  assert.deepEqual(pane.said.map(m => m.text), ['\r']);
});

off('a pane that is only read has the button that attaches, with no message field', DESK, async page => {
  await open(page, {isReadOnly: true});
  await page.locator('[data-pane-view]').getByRole('button', {name: 'Add files'}).waitFor();
});

/** A pane with a file on its way to the hub, which `land` answers. */
async function uploadingA(page: Page) {
  let land = (_: {status?: number; json: object}) => {};
  const answer = new Promise<{status?: number; json: object}>(done => (land = done));
  await page.route(/\/files\?name=/, async route => route.fulfill(await answer));
  const pane = await open(page);
  await page.locator('[data-pane-view] input[type=file]').setInputFiles({name: 'a.txt', mimeType: 'text/plain', buffer: Buffer.from('a')});
  await page.locator('[data-attached="uploading"]').waitFor();
  await terminal(page);
  const sent = () => pane.said.filter(m => m.type !== 'probe').map(m => (m.type === 'file' ? 'file' : m.text));
  /** `x`, Enter, `y`: the Enter and what follows it wait. */
  const enter = async () => {
    await page.keyboard.type('x');
    await page.keyboard.press('Enter');
    await page.keyboard.type('y');
    await page.locator('[data-held-enter]').waitFor();
    assert.deepEqual(sent(), ['x']);
  };
  const uploaded = () => land({json: {file: 'f.txt', name: 'a.txt', marker: 'm'}});
  return {pane, sent, enter, uploaded, fail: () => land({status: 400, json: {error: 'the disk is full'}})};
}

test1440('Enter waits for the file that uploads, then goes after its path, with what was typed behind it', async page => {
  const {pane, sent, enter, uploaded} = await uploadingA(page);
  await enter();
  uploaded();
  await arrived(pane.said, 4);
  assert.deepEqual(sent(), ['x', 'file', '\r', 'y']);
  await page.locator('[data-held-enter]').waitFor({state: 'detached'});
});

for (const [name, key, byte] of [['Escape', 'Escape', '\x1b'], ['Ctrl+C', 'Control+c', '\x03']]) {
  test1440(`${name} takes the held Enter back and goes no further, the next one goes, and the file still goes with no Enter`, async page => {
    const {pane, sent, enter, uploaded} = await uploadingA(page);
    await enter();
    await page.keyboard.press(key);
    await arrived(pane.said, 2);
    await page.locator('[data-held-enter]').waitFor({state: 'detached'});
    await page.waitForTimeout(200);
    assert.deepEqual(sent(), ['x', 'y']);
    await page.keyboard.press(key);
    await arrived(pane.said, 3);
    uploaded();
    await arrived(pane.said, 4);
    await page.waitForTimeout(200);
    assert.deepEqual(sent(), ['x', 'y', byte, 'file']);
  });
}

test1440('removing the file takes the held Enter back', async page => {
  const {pane, sent, enter} = await uploadingA(page);
  await enter();
  await page.getByRole('button', {name: 'Remove a.txt'}).click();
  await arrived(pane.said, 2);
  await page.waitForTimeout(200);
  assert.deepEqual(sent(), ['x', 'y']);
  await page.locator('[data-held-enter]').waitFor({state: 'detached'});
});

test('an upload that fails sends no Enter, and the page says so', () =>
  hub.open('#tab=kanban&token=good', DESK, async page => {
    const {pane, sent, enter, fail} = await uploadingA(page);
    await enter();
    fail();
    await page.getByText('Enter was not sent: a.txt was not uploaded.').first().waitFor();
    await arrived(pane.said, 2);
    await page.waitForTimeout(200);
    assert.deepEqual(sent(), ['x', 'y']);
  }, /status of 400/));

test1440('a connection lost under a held Enter says it as unsent, and the next one gets none of it', async page => {
  const {pane, sent, enter, uploaded} = await uploadingA(page);
  await enter();
  pane.close();
  await page.locator('[data-unsent]').getByText('[Enter]y', {exact: false}).waitFor();
  await page.clock.runFor(2500);
  await page.getByText('Typing goes to this pane').or(page.getByText('Watching')).first().waitFor();
  uploaded();
  await page.waitForTimeout(500);
  assert.ok(!sent().includes('\r') && !sent().includes('y'), `${sent()}`);
});

test1440('leaving the pane under a held Enter sends none of it, and says so', async page => {
  const {sent, enter, uploaded} = await uploadingA(page);
  await enter();
  await page.evaluate(() => void (location.hash = 'kanban'));
  await page.getByText('Not sent to coordinator, left while a file was uploading: [Enter]y').first().waitFor();
  uploaded();
  await page.waitForTimeout(300);
  assert.deepEqual(sent(), ['x']);
});
