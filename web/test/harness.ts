// The built page in a real browser, under the hub's own Content-Security-Policy, against a fake hub.
import {appFile, boardPage} from './appFiles.ts';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {createServer} from 'node:http';
import type {AddressInfo} from 'node:net';
import {after, before} from 'node:test';
import type {Browser, BrowserContextOptions, Page} from 'playwright';
import {engine, isWebKit} from './engine.ts';
import {fontAt} from './fontFiles.ts';

const read = (path: string) => readFileSync(new URL(path, import.meta.url), 'utf8');

/**
 * `answers` gives the body for a path such as `/board`; `undefined` is a 404, and `false` one even
 * for a path with a default. With `now`, the page's date stays there, while its timers run.
 */
export function fakeHub(answers: (path: string, query?: URLSearchParams) => unknown, {clock = true, now}: {clock?: boolean; now?: number} = {}) {
  const page = boardPage();
  const csp = read('../../src/board-csp.txt');
  const asked: string[] = [];
  const server = createServer((request, reply) => {
    const {pathname, searchParams} = new URL(request.url!, 'http://hub');
    if (pathname === '/') return reply.writeHead(200, {'content-type': 'text/html; charset=utf-8', 'content-security-policy': csp}).end(page);
    // The fonts, not among the data a test counts.
    const font = fontAt(pathname);
    if (font) return reply.writeHead(200, {'content-type': 'font/woff2'}).end(font);
    asked.push(pathname);
    // The page's own files; a test may give another terminal or take one away.
    if (appFile(pathname) !== undefined) {
      const other = answers(pathname.replace(/^\/board\/app\/test\//, 'app:'));
      if (other === false) return reply.writeHead(404).end();
      return reply.writeHead(200, {'content-type': 'text/javascript'}).end(typeof other === 'string' ? other : appFile(pathname));
    }
    // A tab asks for it beside `/board`; a test that does not care gets an empty list. The sign-in
    // page asks for the fleet's name.
    const given = answers(pathname, searchParams);
    const body = given === false ? undefined : given ?? (pathname === '/tokens' ? null : pathname === '/kept' ? [] : pathname === '/board/panes' ? {panes: []} : pathname === '/board/say' ? {to: null, questions: [], said: [], answers: []} : pathname === '/ui/fleet' ? {} : undefined);
    if (body === undefined) return reply.writeHead(404).end();
    return reply.writeHead(200, {'content-type': 'application/json'}).end(JSON.stringify(body));
  });
  let browser: Browser;
  let base: string;
  before(async () => {
    await new Promise<void>(done => server.listen(0, '127.0.0.1', done));
    base = `http://127.0.0.1:${(server.address() as AddressInfo).port}/`;
    browser = await engine.launch();
  });
  after(async () => {
    await browser.close();
    server.close();
  });

  /** Opens the page and fails on a script error, a policy violation, or a request to anywhere else. */
  async function open(hash: string, options: BrowserContextOptions, run: (page: Page) => Promise<void>, expected?: RegExp) {
    const context = await browser.newContext(options);
    const problems: string[] = [];
    try {
      const tab = await context.newPage();
      // Time runs as it does, and a test moves it on to what it would wait for.
      if (clock) await tab.clock.install();
      if (now !== undefined) await tab.clock.setFixedTime(now);
      tab.on('pageerror', error => {
        // How WebKit reports a request that a reload cut off.
        if (isWebKit && /due to access control checks\.$/.test(error.message)) return;
        problems.push(error.message);
      });
      tab.on('console', said => {
        if (said.type() === 'error' || /Content Security Policy/.test(said.text())) problems.push(said.text());
      });
      tab.on('request', request => {
        if (!/^(data|blob):/.test(request.url()) && !request.url().startsWith(new URL(base).origin)) problems.push(request.url());
      });
      await tab.goto(base + hash);
      await run(tab);
      assert.deepEqual(problems.filter(problem => !expected?.test(problem)), []);
    } finally {
      await context.close();
    }
  }
  return {open, asked};
}

/**
 * How many tables a box cuts off with `overflow-x: clip`, so nobody can scroll to the rest. Astryx's
 * table box is one for a moment: it scrolls only once it has measured itself (#2526).
 */
const clippedTables = () =>
  [...document.querySelectorAll('table')].filter(table => {
    for (let box = table.parentElement; box; box = box.parentElement) {
      const {overflowX} = getComputedStyle(box);
      if (overflowX !== 'visible') return overflowX === 'clip' && box.clientWidth > 1 && box.scrollWidth > box.clientWidth + 1;
    }
    return false;
  }).length;

/**
 * What runs over an edge: anything past the window's side, and text or a control cut off by the box
 * it is in. A box that scrolls, such as a table, keeps its own content. A table's box is given a
 * moment to start scrolling; one still clipped then is said in words of its own.
 */
export async function overflow(page: Page, settleMs = 2000) {
  // Asked for again, not `waitForFunction`: its predicate needs `eval`, which the page's policy refuses.
  let clipped = await page.evaluate(clippedTables);
  for (const until = Date.now() + settleMs; clipped && Date.now() < until; clipped = await page.evaluate(clippedTables)) await page.waitForTimeout(50);
  const past = await page.evaluate(() => {
    const out: string[] = [];
    for (const node of document.querySelectorAll('main *, [role=main] *, body *')) {
      const box = node.getBoundingClientRect();
      if (box.width <= 1 || box.height <= 1 || box.left >= innerWidth) continue;
      let parent = node.parentElement;
      let clip: DOMRect | null = null;
      let scrolls = false;
      // Inside a box of 1 px that hides the rest: for a screen reader only.
      let unseen = false;
      for (; parent; parent = parent.parentElement) {
        const {overflowX} = getComputedStyle(parent);
        unseen ||= overflowX === 'hidden' && parent.getBoundingClientRect().width <= 1;
        if (overflowX === 'auto' || overflowX === 'scroll') scrolls = parent.scrollWidth > parent.clientWidth && parent.tagName !== 'MAIN' && !!parent.querySelector('table');
        if (scrolls) break;
        // The first box that cuts, such as a table's cell. Go on: the table around it may scroll.
        if (overflowX === 'hidden' && !clip && parent.getBoundingClientRect().width > 1) clip = parent.getBoundingClientRect();
      }
      if (unseen) continue;
      const isText = [...node.childNodes].some(c => c.nodeType === 3 && c.textContent?.trim());
      const isControl = /^(BUTTON|INPUT|svg)$/.test(node.tagName);
      // Past the window's side is fine inside a scrolling table; cut off by its own box never is.
      if ((!scrolls && box.right > innerWidth + 1) || ((isText || isControl) && clip && box.right > clip.right + 1)) out.push(node.outerHTML.slice(0, 160));
    }
    return [...new Set(out)];
  });
  return clipped ? [`${clipped} table(s) cut off for good: the box clips it and cannot be scrolled`, ...past] : past;
}

/** Text shortened with an ellipsis, a table's header included: nothing is cut off. */
export const shortened = () =>
  [...document.querySelectorAll('[role=main] *')]
    .filter(node => getComputedStyle(node).textOverflow === 'ellipsis' && node.scrollWidth > node.clientWidth)
    .map(node => node.textContent!.slice(0, 80));

/** Letters 6% wider than this machine's, as on a machine with other fonts, CI's runner among them. */
export const widen = (page: Page) => page.addStyleTag({content: '* { letter-spacing: 0.06em !important; }'});

/** How many tables are wider than the box they are in. One for a screen reader only is in a box of 1 px. */
export const cutTables = () =>
  [...document.querySelectorAll('table')].filter(table => {
    const box = table.parentElement!.getBoundingClientRect();
    return box.width > 1 && table.getBoundingClientRect().right > box.right + 1;
  }).length;

/** Opens the menu's folded groups, so that a tab under one can be pressed. */
export async function unfold(page: Page) {
  await page.getByRole('link', {name: /^Inbox/}).waitFor();
  for (const group of [/^Work\b/, /^Health\b/]) {
    const row = page.getByRole('button', {name: group});
    // A phone has no side menu: its More page lists them all.
    if ((await row.count()) && (await row.getAttribute('aria-expanded')) === 'false') await row.click();
  }
}
