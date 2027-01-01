// The built page in a real browser, under the hub's own Content-Security-Policy.
import {appFile, boardPage} from './appFiles.ts';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {createServer} from 'node:http';
import type {AddressInfo} from 'node:net';
import {after, before, test} from 'node:test';
import {chromium, type Browser, type BrowserContextOptions, type Page} from 'playwright';
import {polled, soon} from './clock.ts';
import {BOARD, EVERY_TASK, LONG, REDS, TABLES} from './fixture.ts';
import {fontAt} from './fontFiles.ts';
import {widen, unfold} from './harness.ts';

const read = (path: string) => readFileSync(new URL(path, import.meta.url), 'utf8');
const page = boardPage();
const csp = read('../../src/board-csp.txt');
const LABELS = ['Inbox', 'Kanban', 'Tree', 'Agents', 'Worktrees', 'Tasks', 'Resources', 'Findings', 'Flow', 'Doorbells', 'Hosts'];

/** The one-time codes not used yet. */
const unused = new Set(['one', 'two']);
let isDown = false;
let served = BOARD;
let version = 1;
/** Every request for the board: its address and the ETag it sent back. */
const asked: {url: string; sent?: string}[] = [];
/** The hub's next answer, under a new ETag. */
const serve = (board: typeof BOARD) => {
  served = board;
  version++;
};
/** Each request for the page: the ETag it sent back. */
const pages: (string | undefined)[] = [];
/** While set, the page stops after its first script until this resolves. */
let held: Promise<void> | null = null;
let onBoardAsked = () => {};
const server = createServer((request, reply) => {
  const {pathname: path, searchParams} = new URL(request.url!, 'http://hub');
  if (appFile(path) !== undefined) return reply.writeHead(200, {'content-type': 'text/javascript'}).end(appFile(path));
  if (path === '/') {
    pages.push(request.headers['if-none-match']);
    // What the hub sends, which `the_board_page_is_compressed_and_downloaded_once` holds there.
    const headers = {'content-type': 'text/html; charset=utf-8', 'content-security-policy': csp, 'cache-control': 'no-cache', etag: '"page"'};
    if (request.headers['if-none-match'] === headers.etag) return reply.writeHead(304, headers).end();
    reply.writeHead(200, headers);
    if (!held) return reply.end(page);
    const cut = page.indexOf('</script>') + '</script>'.length;
    reply.write(page.slice(0, cut));
    return void held.then(() => reply.end(page.slice(cut)));
  }
  if (path === '/ui/sign-in') {
    let body = '';
    request.on('data', chunk => (body += chunk));
    return void request.on('end', () => {
      const {code} = JSON.parse(body);
      if (code === 'proxied') return reply.writeHead(403).end();
      if (code === 'theirs') return reply.writeHead(409).end();
      if (code === 'broken') return reply.writeHead(500).end();
      if (code === 'silent') return request.socket.destroy();
      if (!unused.delete(code)) return reply.writeHead(410).end();
      reply.writeHead(200, {'content-type': 'application/json'}).end('{"token":"good"}');
    });
  }
  const font = fontAt(path);
  if (font) return reply.writeHead(200, {'content-type': 'font/woff2'}).end(font);
  if (path === '/ui/fleet') return reply.writeHead(200, {'content-type': 'application/json'}).end('{"name":"blue"}');
  if (path !== '/board') return reply.writeHead(404).end();
  if (isDown) return reply.writeHead(503).end();
  if (request.headers.authorization !== 'Bearer good') return reply.writeHead(401).end();
  asked.push({url: request.url!, sent: request.headers['if-none-match']});
  onBoardAsked();
  const isAll = searchParams.has('all');
  const etag = isAll ? `"all-${version}"` : `"${version}"`;
  if (request.headers['if-none-match'] === etag) return reply.writeHead(304).end();
  return reply.writeHead(200, {'content-type': 'application/json', etag}).end(JSON.stringify(isAll ? EVERY_TASK : served));
});

let browser: Browser;
let base: string;
before(async () => {
  await new Promise<void>(done => server.listen(0, '127.0.0.1', done));
  base = `http://127.0.0.1:${(server.address() as AddressInfo).port}/`;
  browser = await chromium.launch();
});
after(async () => {
  await browser.close();
  server.close();
});

/** Opens the page and fails on a script error, a policy violation, or a request to anywhere else. */
async function open(hash: string, options: BrowserContextOptions, run: (page: Page) => Promise<void>) {
  const context = await browser.newContext(options);
  const problems: string[] = [];
  try {
    const tab = await context.newPage();
    // Time runs as it does, and a test moves it on to what it would wait for.
    await tab.clock.install();
    tab.on('pageerror', error => problems.push(error.message));
    tab.on('console', said => {
      if (/Content Security Policy/.test(said.text())) problems.push(said.text());
    });
    tab.on('request', request => {
      if (!/^(data|blob):/.test(request.url()) && !request.url().startsWith(new URL(base).origin)) problems.push(request.url());
    });
    await tab.goto(base + hash);
    await run(tab);
    assert.deepEqual(problems, []);
  } finally {
    await context.close();
  }
}
const title = (tab: Page) => tab.getByRole('heading', {level: 1});
/** Waits until what `read` gives has left `from` and stayed for two frames: a scroll is over. */
async function still(tab: Page, read: () => Promise<number>, from: number) {
  let last = from;
  for (;;) {
    await tab.evaluate(() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done))));
    const now = await read();
    if (now !== from && now === last) return;
    last = now;
  }
}
const saw = async (tab: Page, text: string) => {
  await title(tab).filter({hasText: text}).waitFor();
};

test('the board is asked while the page still downloads, and a repeat open downloads no page', async () => {
  held = new Promise(done => (onBoardAsked = done));
  pages.length = asked.length = 0;
  try {
    await open('#token=good', {}, async tab => {
      await saw(tab, 'Inbox');
      await tab.getByText(/^Live · /).waitFor();
      assert.equal(asked.length, 1, 'the script takes the early answer and does not ask again');
      held = null;
      const again = await tab.context().newPage();
      await again.goto(base);
      await saw(again, 'Inbox');
      assert.deepEqual(pages, [undefined, '"page"']);
    });
  } finally {
    held = null;
    onBoardAsked = () => {};
  }
});

test('a token link signs in, lands on its tab and leaves the address', () =>
  open('#tab=kanban&token=good', {}, async tab => {
    await saw(tab, 'Kanban');
    assert.equal(new URL(tab.url()).hash, '#kanban');
    await tab.getByText(/^Live · /).waitFor();
    await tab.reload();
    await saw(tab, 'Kanban');
  }));

test('a refused token says so, a good one opens the board, Sign out forgets it', () =>
  open('', {}, async tab => {
    const field = tab.getByLabel('Hub token');
    await field.fill('bad');
    await field.press('Enter');
    await tab.getByText('The hub refused this token.').first().waitFor();
    await field.fill('good');
    await tab.getByRole('button', {name: 'Open the board'}).click();
    await saw(tab, 'Inbox');
    await tab.getByRole('button', {name: 'Sign out'}).click();
    await field.waitFor();
    assert.equal(await tab.evaluate(() => localStorage.getItem('agent-fleet-token')), null);
  }));

test('a token that arrives by the address clears the refusal, so Sign out says nothing of it', () =>
  open('', {}, async tab => {
    const field = tab.getByLabel('Hub token');
    await field.fill('bad');
    await field.press('Enter');
    await tab.getByText('The hub refused this token.').first().waitFor();
    await tab.evaluate(() => void (location.hash = '#token=good'));
    await saw(tab, 'Inbox');
    await tab.getByRole('button', {name: 'Sign out'}).click();
    await field.waitFor();
    // The field's own state: the library's live region keeps what it last announced.
    assert.notEqual(await field.getAttribute('aria-invalid'), 'true');
  }));

test('Findings: what needs a person on top, the rest by kind, filtered', async () => {
  serve(LONG);
  try {
    await open('#tab=findings&token=good', {}, async tab => {
      await tab.getByText('One finding needs you. The fleet handles the other 41 itself.').waitFor();
      await tab.getByText('fresh session did not start; the pane is at the shell').waitFor();
      await tab.getByRole('heading', {level: 2, name: 'stale'}).waitFor();
      await tab.getByText('No rule for this kind yet; see the detail.').waitFor();
      await tab.getByText('agent-fleet keep', {exact: true}).waitFor();
      const filter = tab.getByRole('textbox', {name: 'Filter'});
      await filter.fill('no such thing');
      await tab.getByRole('heading', {name: 'Nothing matches the filter'}).waitFor();
      await filter.fill('KEPT');
      await tab.getByRole('heading', {level: 2, name: 'kept'}).waitFor();
      assert.equal(await tab.getByRole('heading', {level: 2, name: 'stale'}).count(), 0);
    });
  } finally {
    serve(BOARD);
  }
});

test('a refresh and a tab change keep the filter, the caret, closed groups and the scroll', async () => {
  serve(LONG);
  try {
    await open('#tab=findings&token=good', {viewport: {width: 1440, height: 600}}, async tab => {
      const filter = tab.getByRole('textbox', {name: 'Filter'});
      await filter.fill('agent');
      await filter.press('ArrowLeft');
      const stale = tab.getByRole('button', {name: /^stale/});
      await stale.click();
      const heading = () => tab.getByRole('heading', {level: 2, name: 'hung'}).evaluate(h => h.getBoundingClientRect().top);
      await tab.mouse.move(700, 400);
      const before = await heading();
      await tab.mouse.wheel(0, 300);
      await still(tab, heading, before);
      const top = await heading();
      serve({...LONG, findings: [...LONG.findings]});
      await polled(tab);
      assert.equal(await heading(), top);
      assert.equal(await filter.inputValue(), 'agent');
      assert.equal(await filter.evaluate((input: HTMLInputElement) => input.selectionStart), 4);
      assert.equal(await stale.getAttribute('aria-expanded'), 'false');
      await unfold(tab);
      await tab.getByRole('link', {name: /^Kanban\b/}).click();
      await saw(tab, 'Kanban');
      await tab.goBack();
      await saw(tab, 'Findings');
      assert.equal(await heading(), top);
      assert.equal(await stale.getAttribute('aria-expanded'), 'false');
      await tab.reload();
      await saw(tab, 'Findings');
      await tab.getByRole('heading', {level: 2, name: 'hung'}).waitFor();
      // A reload opens the groups and empties the filter; the scroll comes back.
      await tab.waitForFunction(
        was => [...document.querySelectorAll('h2')].some(h => h.textContent === 'hung' && Math.abs(h.getBoundingClientRect().top - was) < 200),
        top,
      );
    });
  } finally {
    serve(BOARD);
  }
});

test('red is only for what needs a person, and it says who handles it', async () => {
  serve(LONG);
  try {
    await open('#tab=findings&token=good', {}, async tab => {
      await tab.getByText('Handled by the coordinator, then you.').waitFor();
      assert.equal(await tab.locator('.astryx-banner[data-status=error]').count(), 1);
      await tab.getByText(/^Waiting for you: /).waitFor();
    });
  } finally {
    serve(BOARD);
  }
});

test('a bar that waits for you and the line under the title never say opposite things', async () => {
  serve({
    ...BOARD,
    state: {...BOARD.state, episodes: {'agent:studio/acme/cart': {program: {cause: 'question', since: '2026-01-01T00:00:00Z', detail: 'Overwrite the file? (y/n)'}}}},
    findings: [{kind: 'stale', subject: 'agent:studio/acme/cart', detail: 'idle for 6h 10m; nothing open'}],
  });
  try {
    await open('#tab=findings&token=good', {}, async tab => {
      await tab.getByText(/^Waiting for you: /).waitFor();
      await tab.getByText('No finding needs you. The fleet handles the one itself.').waitFor();
      assert.equal(await tab.getByText(/Nothing needs you|the principal/).count(), 0);
    });
  } finally {
    serve(BOARD);
  }
});

test('Agents and Tasks are tables with the old columns; a phone drops Branch and Host', async () => {
  serve(TABLES);
  try {
    await open('#tab=agents&token=good', {viewport: {width: 1440, height: 900}}, async tab => {
      await tab.getByRole('table').waitFor();
      const head = () => tab.getByRole('columnheader').allInnerTexts();
      assert.deepEqual(await head(), ['Agent', 'State', 'Findings', 'For', 'Task', 'Role', 'Branch', 'Host']);
      await unfold(tab);
      await tab.getByRole('link', {name: /^Tasks\b/}).click();
      await tab.getByRole('heading', {level: 2, name: 'Release gates'}).waitFor();
      await tab.getByRole('heading', {level: 2, name: 'Tasks'}).waitFor();
      assert.equal(await tab.getByRole('link', {name: /Cart totals/}).getAttribute('href'), '#tasks/task=task%3Aacme%2Fshop%237');
      // Its own address is no link, on the list or on its page.
      assert.match((await tab.getByRole('link', {name: /not a web address/}).getAttribute('href'))!, /^#tasks\/task=/);
      assert.equal(await tab.getByText('Ended long ago').count(), 0);
      await tab.getByRole('button', {name: 'Show ended'}).click();
      await tab.getByRole('button', {name: 'show all 3'}).click();
      await tab.getByText('Ended long ago').waitFor();
      await tab.getByRole('button', {name: 'show the last 7 days'}).click();
      await tab.getByText('Ended long ago').waitFor({state: 'detached'});
    });
    await open('#tab=agents&token=good', {viewport: {width: 390, height: 844}}, async tab => {
      await tab.getByRole('table').waitFor();
      const head = await tab.getByRole('columnheader').allInnerTexts();
      assert.ok(!head.includes('Branch') && !head.includes('Host'), head.join());
      // The table scrolls inside itself, not the page.
      assert.ok(await tab.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    });
  } finally {
    serve(BOARD);
  }
});

test('Agents lists the sessions outside the fleet in their own group, absent without any', async () => {
  const unmanaged = {'studio:7': {host: 'studio', pid: 7, program: 'claude', cwd: '/src/shop', since: '2026-01-01T00:00:00Z'}};
  try {
    await open('#tab=agents&token=good', {viewport: {width: 390, height: 844}}, async tab => {
      await saw(tab, 'Agents');
      assert.equal(await tab.getByRole('heading', {name: 'Running outside the fleet'}).count(), 0);
    });
    serve({...BOARD, state: {...BOARD.state, agents: {}, unmanaged}});
    await open('#tab=agents&token=good', {viewport: {width: 390, height: 844}}, async tab => {
      await tab.getByRole('heading', {level: 2, name: 'Running outside the fleet'}).waitFor();
      await tab.getByText('/src/shop').waitFor();
      await tab.getByText(/cannot message, steer or retire them/).waitFor();
      await tab.getByRole('heading', {name: 'No agents up'}).waitFor();
      assert.ok(await tab.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    });
  } finally {
    serve(BOARD);
  }
});

test('each address of the board sends back only its own ETag', async () => {
  serve(TABLES);
  asked.length = 0;
  try {
    await open('#tab=tasks&token=good', {}, async tab => {
      // A poll that sends an ETag back: the second one after the address was asked first.
      const revalidated = async (isAll: boolean, from: number) => {
        while (!asked.slice(from).some(a => a.sent && a.url.includes('all=1') === isAll)) await polled(tab);
      };
      await revalidated(false, 0);
      await tab.getByRole('button', {name: 'Show ended'}).click();
      await tab.getByRole('button', {name: 'show all 3'}).click();
      await tab.getByText('Ended long ago').waitFor();
      await revalidated(true, 0);
      const back = asked.length;
      await tab.getByRole('button', {name: 'show the last 7 days'}).click();
      await tab.getByText('Ended long ago').waitFor({state: 'detached'});
      await revalidated(false, back);
      for (const {url, sent} of asked) if (sent) assert.equal(sent.startsWith('"all-'), url.includes('all=1'), `${url} sent ${sent}`);
    });
  } finally {
    serve(BOARD);
  }
});

test('Agents and Tasks show red only for what a person must act on', async () => {
  serve(REDS);
  try {
    await open('#tab=agents&token=good', {}, async tab => {
      const red = () => tab.getByRole('main').locator('.astryx-token[data-color="red"]').allTextContents();
      await tab.getByRole('table').waitFor();
      await tab.getByRole('table').getByText('stale', {exact: true}).waitFor();
      assert.deepEqual(await red(), ['bug']);
      await unfold(tab);
      await tab.getByRole('link', {name: /^Tasks\b/}).click();
      await tab.getByText('Failed import').waitFor();
      // The newest run of the gate and its red lane; the older run and the failed task are not red.
      assert.deepEqual(await red(), ['red', 'tests']);
      assert.equal(await tab.getByRole('main').locator('.astryx-token', {hasText: /^red$/}).count(), 2);
    });
  } finally {
    serve(BOARD);
  }
});

test('at 1440, 2529 and 2560 px every column of a table is in view', async () => {
  serve(TABLES);
  try {
    for (const width of [1440, 2529, 2560]) {
      for (const hash of ['#tab=agents&token=good', '#tab=tasks&token=good']) {
        await open(hash, {viewport: {width, height: 900}}, async tab => {
          await tab.getByRole('table').first().waitFor();
          const scrolling = () =>
            [...document.querySelectorAll('.astryx-table-scroll-wrapper')].filter(box => box.scrollWidth > box.clientWidth + 1).map(box => `${box.scrollWidth} in ${box.clientWidth}`);
          assert.deepEqual(await tab.evaluate(scrolling), [], `${hash} at ${width}`);
        });
      }
    }
  } finally {
    serve(BOARD);
  }
});

test('at 1440 px a host name stays on one line', async () => {
  serve(TABLES);
  try {
    await open('#tab=agents&token=good', {viewport: {width: 1440, height: 900}}, async tab => {
      const lines = await tab.getByText('Mill.local', {exact: true}).evaluate(node => {
        const range = document.createRange();
        range.selectNodeContents(node);
        return new Set([...range.getClientRects()].map(rect => Math.round(rect.top))).size;
      });
      assert.equal(lines, 1);
    });
  } finally {
    serve(BOARD);
  }
});

test('on a phone a task title and its state are in view without scrolling, the code under the title', async () => {
  serve(TABLES);
  try {
    await open('#tab=tasks&token=good', {viewport: {width: 390, height: 844}}, async tab => {
      const title = tab.getByRole('link', {name: /Cart totals/});
      const code = tab.getByText('acme/shop#7', {exact: true});
      const [above, below] = [(await title.boundingBox())!, (await code.boundingBox())!];
      assert.ok(above.x >= 0 && above.x + above.width <= 390, `title at ${above.x}, ${above.width} wide`);
      assert.ok(below.y > above.y, 'the code is under the title');
      for (const word of ['working', 'Not started']) {
        const state = (await tab.getByRole('table').last().getByText(word, {exact: true}).boundingBox())!;
        assert.ok(state.x + state.width <= 390, `${word} ends at ${state.x + state.width}`);
      }
      assert.ok(!(await tab.getByRole('columnheader').allInnerTexts()).includes('Title'));
    });
  } finally {
    serve(BOARD);
  }
});

test('no header, tag or name in a table is cut off, also on a phone', async () => {
  serve(TABLES);
  try {
    for (const width of [390, 1440]) {
      for (const hash of ['#tab=agents&token=good', '#tab=tasks&token=good']) {
        await open(hash, {viewport: {width, height: 900}}, async tab => {
          await tab.getByRole('table').first().waitFor();
          // On a phone, with letters 6% wider than this machine's, as with CI's fonts.
          if (width === 390) await widen(tab);
          const cut = () =>
            [...document.querySelectorAll('table *')]
              .filter(node => getComputedStyle(node).textOverflow === 'ellipsis' && node.scrollWidth > node.clientWidth)
              .map(node => node.textContent!.slice(0, 80));
          assert.deepEqual(await tab.evaluate(cut), [], `${hash} at ${width}`);
        });
      }
    }
  } finally {
    serve(BOARD);
  }
});

test('the bars show above the other tabs, not above the Inbox', async () => {
  serve(LONG);
  try {
    await open('#tab=kanban&token=good', {}, async tab => {
      await tab.getByRole('link', {name: 'Open', exact: true}).waitFor();
      await tab.getByText(/^Waiting for you: /).waitFor();
      await tab.getByRole('link', {name: /^Inbox\b/}).click();
      await saw(tab, 'Inbox');
      // The Inbox has the fleet's alarm in its own place (#2881), and no bar of a wait.
      await tab.getByText(/needs? you/).first().waitFor();
      assert.equal(await tab.getByText(/^Waiting for /).count(), 0);
    });
  } finally {
    serve(BOARD);
  }
});

test('every tab is a link with its address, and Back returns', () =>
  open('#token=good', {}, async tab => {
    await saw(tab, 'Inbox');
    await unfold(tab);
    for (const label of LABELS) {
      const link = tab.getByRole('link', {name: new RegExp(`^${label}\\b`)});
      assert.equal(await link.getAttribute('href'), `#${label.toLowerCase()}`);
    }
    for (const label of ['Kanban', 'Inbox', 'Kanban']) {
      await tab.getByRole('link', {name: new RegExp(`^${label}\\b`)}).click();
      await saw(tab, label);
    }
    await tab.goBack();
    await saw(tab, 'Inbox');
  }));

test('a hub that stops answering keeps the board and says how old it is', () =>
  open('#token=good', {}, async tab => {
    await tab.getByText(/^Live · /).waitFor();
    isDown = true;
    try {
      await soon(tab, tab.getByText(/^Showing data from /).waitFor());
      await tab.getByText('The hub answered 503. Retrying every 3 seconds.').waitFor();
    } finally {
      isDown = false;
    }
    await soon(tab, tab.getByText(/^Live · /).waitFor());
  }));

test('the theme and its fonts load, light and dark', () =>
  open('#token=good', {colorScheme: 'light'}, async tab => {
    await saw(tab, 'Inbox');
    const ink = () => title(tab).evaluate(heading => getComputedStyle(heading).color);
    const light = await ink();
    await tab.getByRole('button', {name: 'Switch to dark mode'}).click();
    await tab.getByRole('button', {name: 'Switch to light mode'}).waitFor();
    assert.notEqual(await ink(), light);
    const fonts = await tab.evaluate(async () => {
      await document.fonts.ready;
      return [...document.fonts].filter(font => font.status === 'loaded').map(font => font.family.replaceAll('"', ''));
    });
    assert.deepEqual([...new Set(fonts)].sort(), ['Figtree', 'JetBrains Mono']);
  }));

for (const width of [390, 1440, 2529]) {
  test(`nothing runs over the edge at ${width} px`, async () => {
    const over = () => {
      const wide = [...document.querySelectorAll('body *')].filter(node => {
        const box = node.getBoundingClientRect();
        const inTable = node.parentElement!.closest('.astryx-table-scroll-wrapper');
        return !inTable && box.width > 0 && box.height > 0 && box.left < innerWidth && box.right > innerWidth + 1;
      });
      const spilled = [...document.querySelectorAll('[role=alert], [role=status], li, h1, h2')].flatMap(box => {
        const edge = box.getBoundingClientRect().right;
        return [...box.querySelectorAll('span, p, code, svg, button')].filter(node => {
          const inner = node.getBoundingClientRect();
          const clipped = node.parentElement!.closest('[style*=ellipsis], .astryx-text');
          return inner.width > 0 && inner.right > edge + 1 && !(clipped && getComputedStyle(clipped).overflow !== 'visible');
        });
      });
      return [...wide, ...spilled].map(node => node.outerHTML.slice(0, 120));
    };
    const viewport = {width, height: 900};
    await open('', {viewport}, async tab => {
      await tab.getByLabel('Hub token').waitFor();
      assert.deepEqual(await tab.evaluate(over), []);
    });
    await open('#token=good', {viewport}, async tab => {
      await saw(tab, 'Inbox');
      assert.deepEqual(await tab.evaluate(over), []);
    });
    serve(LONG);
    try {
      for (const hash of ['#tab=findings&token=good', '#tab=kanban&token=good']) {
        await open(hash, {viewport}, async tab => {
          // Above Kanban the findings are one line (#2881).
          await tab.getByText(hash.includes('findings') ? /fresh session did not start/ : /finding(s)? needs? you/).first().waitFor();
          assert.deepEqual(await tab.evaluate(over), []);
          // Nothing is cut off either: a long name or detail wraps.
          const cut = () =>
            [...document.querySelectorAll('main *')]
              .filter(node => getComputedStyle(node).textOverflow === 'ellipsis' && node.scrollWidth > node.clientWidth)
              .map(node => node.textContent!.slice(0, 80));
          assert.deepEqual(await tab.evaluate(cut), []);
        });
      }
    } finally {
      serve(BOARD);
    }
  });
}

test('a one-time code signs in and leaves the address, and works once', () =>
  open('#code=one', {}, async tab => {
    await saw(tab, 'Inbox');
    await tab.getByText(/^Live · /).waitFor();
    assert.equal(new URL(tab.url()).hash, '#inbox');
    // A used code in another browser: the page that asks for the token.
    const other = await browser.newContext();
    try {
      const again = await other.newPage();
      await again.goto(base + '#code=one');
      await again.getByLabel('Hub token').waitFor();
      assert.equal(new URL(again.url()).hash, '#inbox');
    } finally {
      await other.close();
    }
    // In the signed-in browser the used code leaves that sign-in as it is, also over the open board.
    await tab.evaluate(() => void (location.hash = '#code=one'));
    await tab.waitForFunction(() => location.hash === '#inbox');
    await saw(tab, 'Inbox');
    assert.equal(await tab.evaluate(() => localStorage.getItem('agent-fleet-token')), 'good');
  }));

test('a one-time code opened over an open tab that asks for the token signs it in', () =>
  open('', {}, async tab => {
    await tab.getByLabel('Hub token').waitFor();
    await tab.evaluate(() => void (location.hash = '#code=two'));
    await saw(tab, 'Inbox');
    assert.equal(new URL(tab.url()).hash, '#inbox');
  }));

test('the sign-in page names the command with the fleet, and says why a link did not sign in', async () => {
  await open('', {}, async tab => {
    await tab.getByText('agent-fleet --instance blue ui').waitFor();
    assert.equal(await tab.getByText(/used already|the hub sees/).count(), 0);
  });
  await open('#code=spent', {}, tab => tab.getByText(/used already or is older than 10 minutes/).waitFor());
  await open('#code=theirs', {}, async tab => {
    await tab.getByText('This link was made for another user of this computer.').waitFor();
    await tab.getByText('agent-fleet --instance blue ui --link prints').waitFor();
    assert.equal(await tab.getByText(/used already/).count(), 0);
  });
  await open('#code=proxied', {}, async tab => {
    await tab.getByText(/not the one the hub sees/).waitFor();
    assert.equal(await tab.getByText(/used already/).count(), 0);
  });
});

test('a hub that fails or does not answer is not told as a used link', async () => {
  for (const code of ['broken', 'silent'])
    await open(`#code=${code}`, {}, async tab => {
      await tab.getByText('The hub did not answer.').waitFor();
      assert.equal(await tab.getByText(/used already|the hub sees/).count(), 0);
    });
});

test('a finding has an address of its own, and a bug the fleet caught can be reported (#2881)', async () => {
  serve({...BOARD, findings: [{kind: 'bug', subject: 'x/100% y', detail: 'an impossible state'}]});
  try {
    await open('#tab=findings&token=good', {}, async tab => {
      const report = tab.getByRole('link', {name: 'Report it'});
      assert.match((await report.getAttribute('href'))!, /^https:\/\/github\.com\/kirmalyshev\/agent-fleet\/issues\/new\?/);
      assert.equal(await tab.locator('[data-marked]').count(), 0);
      await tab.evaluate(() => void (location.hash = `findings/${encodeURIComponent('bug x/100% y')}`));
      await tab.locator('[data-marked]').waitFor();
      assert.equal(await tab.getByText('Handled by you.').count(), 0);
    });
  } finally {
    serve(BOARD);
  }
});
