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

/** Once the room has shrunk, what is typed in comes into it, with what is marked to stay by it. */
export function useKeptInSight(box: RefObject<HTMLElement | null>, seen: Seen | null) {
  useEffect(() => {
    const typed = document.activeElement;
    if (!seen || !typed?.matches('textarea') || !box.current?.contains(typed)) return;
    (typed.closest('[data-keep-seen]') ?? typed).scrollIntoView({block: 'nearest'});
  }, [box, seen?.height]);
}
