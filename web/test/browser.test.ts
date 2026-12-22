// The built page in a real browser, under the hub's own Content-Security-Policy.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {createServer} from 'node:http';
import type {AddressInfo} from 'node:net';
import {after, before, test} from 'node:test';
import {chromium, type Browser, type BrowserContextOptions, type Page} from 'playwright';
import {BOARD} from './fixture.ts';

const read = (path: string) => readFileSync(new URL(path, import.meta.url), 'utf8');
const page = read('../../src/board-next.html');
const csp = /const BOARD_CSP: &str = "([^"]+)"/.exec(read('../../src/hub.rs'))![1];
const LABELS = ['Inbox', 'Kanban', 'Tree', 'Agents', 'Worktrees', 'Tasks', 'Resources', 'Findings', 'Flow', 'Doorbells', 'Hosts'];

let isDown = false;
const server = createServer((request, reply) => {
  const {pathname: path, searchParams} = new URL(request.url!, 'http://hub');
  if (path === '/' && searchParams.has('old')) return reply.writeHead(200, {'content-type': 'text/html'}).end('<h1>old board</h1>');
  if (path === '/') return reply.writeHead(200, {'content-type': 'text/html; charset=utf-8', 'content-security-policy': csp}).end(page);
  if (path !== '/board') return reply.writeHead(404).end();
  if (isDown) return reply.writeHead(503).end();
  if (request.headers.authorization !== 'Bearer good') return reply.writeHead(401).end();
  if (request.headers['if-none-match'] === '"1"') return reply.writeHead(304).end();
  return reply.writeHead(200, {'content-type': 'application/json', etag: '"1"'}).end(JSON.stringify(BOARD));
});

let browser: Browser;
let base: string;
before(async () => {
  await new Promise<void>(done => server.listen(0, '127.0.0.1', done));
  base = `http://127.0.0.1:${(server.address() as AddressInfo).port}/?next`;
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
const saw = async (tab: Page, text: string) => {
  await title(tab).filter({hasText: text}).waitFor();
};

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

test('every tab is a link with its address, and Back returns', () =>
  open('#token=good', {}, async tab => {
    await saw(tab, 'Inbox');
    for (const label of LABELS) {
      const link = tab.getByRole('link', {name: new RegExp(`^${label}\\b`)});
      assert.equal(await link.getAttribute('href'), `#${label.toLowerCase()}`);
    }
    // The tabs of this page; a tab on the old board is switch.browser.test.ts's.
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
      await tab.getByText(/^Showing data from /).waitFor({timeout: 10_000});
      await tab.getByText('The hub answered 503. Retrying every 3 seconds.').waitFor();
    } finally {
      isDown = false;
    }
    await tab.getByText(/^Live · /).waitFor({timeout: 10_000});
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
        return box.width > 0 && box.height > 0 && box.left < innerWidth && box.right > innerWidth + 1;
      });
      return wide.map(node => node.outerHTML.slice(0, 120));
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
  });
}
