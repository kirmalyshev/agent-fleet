// The page's clock, moved by a test: its polls, holds and countdowns come at once.
import type {Page, Request} from 'playwright';

/** A hub whose clock stops and moves with the page's, so its deadlines do too. */
type Clocked = {freeze: (at: number) => void; advance: (ms: number) => void};

/** Calls `move` until `seen` settles. */
async function until<T>(seen: Promise<T>, move: () => Promise<unknown>): Promise<T> {
  let isOver = false;
  const over = seen.then(
    () => void (isOver = true),
    () => void (isOver = true),
  );
  while (!isOver) {
    await move();
    await Promise.race([over, new Promise(next => setTimeout(next, 20))]);
  }
  return seen;
}

/** A poll that began after this call and has its answer. */
async function nextPoll(page: Page) {
  const begun = new Set<Request>();
  const note = (request: Request) => void begun.add(request);
  page.on('request', note);
  try {
    const answer = await page.waitForResponse(response => begun.has(response.request()) && new URL(response.url()).pathname === '/board');
    // A 304 has no body, and Playwright never calls it finished.
    if (answer.status() !== 304) await answer.finished();
  } finally {
    page.off('request', note);
  }
}

/**
 * Moves the clock a poll at a time until `seen` settles. For what comes with a poll: the page asks
 * again 3 s after each answer. The page needs `page.clock.install()` before it loads.
 */
export const soon = <T>(page: Page, seen: Promise<T>) => until(seen, () => page.clock.runFor(3000));

/** Waits for a poll that began after this call, so what the hub holds now is on the page. */
export const polled = (page: Page) => soon(page, nextPoll(page));

export async function pass(page: Page, hub: Clocked, ms: number) {
  hub.advance(ms);
  await page.clock.runFor(ms);
}

/**
 * Stops the page's clock and the fake hub's on the same whole second. From then on both move only
 * by `pass`, so a deadline can be checked to the tenth of a second.
 */
export async function freeze(page: Page, hub: Clocked) {
  const at = (Math.ceil((await page.evaluate(() => Date.now())) / 1000) + 1) * 1000;
  await page.clock.pauseAt(at);
  hub.freeze(at);
}
