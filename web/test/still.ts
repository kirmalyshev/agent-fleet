import type {Page} from 'playwright';

/**
 * Waits until nothing on the page is moving: a window that opens is measured where it comes to
 * rest. A click waits for that by itself, a measure does not. What turns for ever is left out.
 */
export const still = (page: Page) =>
  page.evaluate(async () => {
    const moving = () => document.getAnimations().filter(a => a.playState === 'running' && a.effect!.getComputedTiming().endTime !== Infinity);
    for (let now = moving(); now.length; now = moving()) await Promise.allSettled(now.map(a => a.finished));
  });
