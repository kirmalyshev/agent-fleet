// Each tab's scroll comes back with it, on a tab change and on reload (#1255).
import {useEffect, useLayoutEffect, useRef} from 'react';
import type {Tab} from './address.ts';

const KEY = 'agent-fleet-token-scroll';

function saved(): Partial<Record<Tab, number>> {
  try {
    return JSON.parse(sessionStorage.getItem(KEY) ?? '{}') as Partial<Record<Tab, number>>;
  } catch {
    return {};
  }
}

/** Whether the tab the address names comes back scrolled from its top. */
export const isScrolled = () => (saved()[location.hash.slice(1).split('/')[0] as Tab] ?? 0) > 0;

/**
 * The returned ref goes on the tab's scrolling element. `isReady` says its content is drawn;
 * `isAskedFor` says the address names a card, which wins over the saved place.
 */
export function useTabScroll(tab: Tab, isReady: boolean, isAskedFor: boolean) {
  const ref = useRef<HTMLDivElement>(null);
  const asked = useRef(isAskedFor);
  asked.current = isAskedFor;
  useLayoutEffect(() => {
    const element = ref.current;
    if (element && isReady && !asked.current) element.scrollTop = saved()[tab] ?? 0;
  }, [tab, isReady]);
  useEffect(() => {
    const element = ref.current;
    if (!element || !isReady) return;
    const keep = () => {
      try {
        sessionStorage.setItem(KEY, JSON.stringify({...saved(), [tab]: element.scrollTop}));
      } catch {
        // The place then lasts no longer than the page.
      }
    };
    element.addEventListener('scroll', keep, {passive: true});
    return () => element.removeEventListener('scroll', keep);
  }, [tab, isReady]);
  return ref;
}
