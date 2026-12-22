import {useLayoutEffect, useRef} from 'react';
import type {Tab} from './address.ts';

const KEY = 'agent-fleet-next-scroll';

function kept(): Partial<Record<Tab, number>> {
  try {
    return JSON.parse(sessionStorage.getItem(KEY) ?? '{}');
  } catch {
    return {};
  }
}

/**
 * Each tab's scroll comes back with it, on a tab change and on reload (#1255), for as long as
 * this browser tab lives. `isReady` is whether the tab's content is drawn.
 */
export function useTabScroll(tab: Tab, isReady: boolean) {
  const ref = useRef<HTMLDivElement>(null);
  const positions = useRef(kept());
  useLayoutEffect(() => {
    const scroller = ref.current;
    if (!scroller || !isReady) return;
    scroller.scrollTop = positions.current[tab] ?? 0;
    const keep = () => {
      positions.current[tab] = scroller.scrollTop;
      try {
        sessionStorage.setItem(KEY, JSON.stringify(positions.current));
      } catch {
        // Storage refused: the position lasts until a reload.
      }
    };
    scroller.addEventListener('scroll', keep, {passive: true});
    return () => scroller.removeEventListener('scroll', keep);
  }, [tab, isReady]);
  return ref;
}
