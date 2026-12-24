// Who opens Start new's window: `StartNew.tsx` while it is mounted.
let opener: (() => void) | undefined;

export function setOpener(open: (() => void) | undefined) {
  opener = open;
}

/** Start new, for a click, a key press or a drop; nothing before the board is there. */
export const openStartNew = () => opener?.();
