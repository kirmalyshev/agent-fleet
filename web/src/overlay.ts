// The look the command menu and the list of keys share: a quiet panel over the page, a thin
// border, soft depth, and a short, small entrance that reduced motion switches off.
import {useEffect, useRef} from 'react';
import type {CSSProperties} from 'react';

export const PANEL: CSSProperties = {
  borderRadius: 12,
  border: '1px solid var(--color-border)',
  background: 'var(--color-background-popover)',
  boxShadow: '0 24px 64px -16px var(--color-shadow), 0 8px 24px -12px var(--color-shadow)',
  overflow: 'hidden',
};

/** Plays the entrance on the dialog each time it opens. */
export function useEntrance(isOpen: boolean) {
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    if (!isOpen || matchMedia('(prefers-reduced-motion: reduce)').matches) return;
    ref.current?.animate(
      [
        {opacity: 0, transform: 'translateY(-4px) scale(0.985)'},
        {opacity: 1, transform: 'none'},
      ],
      {duration: 150, easing: 'cubic-bezier(0.2, 0, 0, 1)'},
    );
  }, [isOpen]);
  return ref;
}
