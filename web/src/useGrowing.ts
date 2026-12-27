// A long list a screen at a time (#1534): the first rows now, the rest right after the paint. All of
// them end up on the page, so find in page, J and K, and a link to one still reach them.
import {startTransition, useEffect, useState} from 'react';
import {isScrolled} from './scroll.ts';

/** About a screen of rows. */
const ROWS = 15;
/** How many each later draw adds: small enough to leave a key or a click its turn. */
const STEP = 50;

/**
 * How many of `total` to draw now. All of them at once when `isWhole` says one of them is asked for,
 * or the tab comes back scrolled: its place is among rows that must be there to be scrolled to.
 */
export function useGrowing(total: number, first = ROWS, isWhole = false): number {
  const [shown, setShown] = useState(() => (isScrolled() ? Infinity : first));
  useEffect(() => {
    // All drawn, a short list too: a row that comes later is drawn as it comes, and none that
    // is on the page is taken off to make room, with the focus or a draft in it.
    if (shown >= total) {
      if (total) setShown(Infinity);
      return;
    }
    let timer: ReturnType<typeof setTimeout>;
    // After the paint of what is already there.
    const frame = requestAnimationFrame(() => (timer = setTimeout(() => startTransition(() => setShown(shown + STEP)))));
    return () => {
      cancelAnimationFrame(frame);
      clearTimeout(timer);
    };
  }, [shown, total]);
  return isWhole ? total : Math.min(shown, total);
}
