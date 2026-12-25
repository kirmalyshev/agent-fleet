// The windows of the board are the library's as the theme draws them. Ours is their short, small
// entrance, which reduced motion switches off: the library's window has no setting for one.

import {useEffect, useRef} from 'react';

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
