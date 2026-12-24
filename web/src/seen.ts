// The part of the page that is seen (#1659). iOS lays its keyboard over the page and does not make
// the page smaller, so neither `dvh` nor a fixed box knows about it: only `visualViewport` does.
import {useEffect, useState, type RefObject} from 'react';

export type Seen = {top: number; height: number};

/** Less than this under the page's height is a browser's own bar, not a keyboard. */
const KEYBOARD = 80;

function read(): Seen | null {
  const view = window.visualViewport;
  // A pinch zoom shows a part of the page too, and nothing should move for it.
  if (!view || view.scale > 1.01 || document.documentElement.clientHeight - view.height < KEYBOARD) return null;
  return {top: Math.round(view.offsetTop), height: Math.round(view.height)};
}

/** Where the page is seen while something lies over it; `null` while all of it is. */
export function useSeen(): Seen | null {
  const [seen, setSeen] = useState(read);
  useEffect(() => {
    const view = window.visualViewport;
    if (!view) return;
    const look = () => setSeen(was => {
      const now = read();
      return was?.top === now?.top && was?.height === now?.height ? was : now;
    });
    view.addEventListener('resize', look);
    view.addEventListener('scroll', look);
    look();
    return () => {
      view.removeEventListener('resize', look);
      view.removeEventListener('scroll', look);
    };
  }, []);
  return seen;
}

/**
 * While something covers the page, what is typed in stays in sight, with what is marked to stay by
 * it: as the room shrinks, and as that box grows. Not at every key press, so whoever scrolled up
 * to read is not pulled back.
 */
export function useKeptInSight(box: RefObject<HTMLElement | null>, seen: Seen | null) {
  const isCovered = seen !== null;
  useEffect(() => {
    if (!isCovered) return;
    let watch: ResizeObserver | undefined;
    const drop = () => watch?.disconnect();
    const follow = () => {
      drop();
      const typed = document.activeElement;
      if (!typed?.matches('textarea') || !box.current?.contains(typed)) return;
      const kept = typed.closest('[data-keep-seen]') ?? typed;
      // It is called as it starts to watch too.
      watch = new ResizeObserver(() => kept.scrollIntoView({block: 'nearest'}));
      watch.observe(kept);
    };
    follow();
    // The focus may move while the keyboard stays up.
    document.addEventListener('focusin', follow);
    document.addEventListener('focusout', drop);
    return () => {
      drop();
      document.removeEventListener('focusin', follow);
      document.removeEventListener('focusout', drop);
    };
  }, [box, isCovered, seen?.height]);
}
