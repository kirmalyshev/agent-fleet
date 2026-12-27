// The mark that J, K and the arrows move over whatever a tab lists (#1560): a card, a table's row,
// a list's or a tree's item. It is the focus, on the item itself, so Tab goes on from there.
import {markMoved} from './tabs/Inbox.tsx';

/** A card, a row, an item. One that holds another is taken whole, except a tree's, which all count. */
const ITEMS = '[data-card], [data-row], tbody tr, li';

function items(): HTMLElement[] {
  const main = document.querySelector('main, [role=main]');
  return [...(main?.querySelectorAll<HTMLElement>(ITEMS) ?? [])].filter(item => {
    const outer = item.parentElement!.closest(ITEMS);
    return item.checkVisibility() && (item.matches('[role=treeitem]') || !outer || !main!.contains(outer));
  });
}

const itemAt = (element: Element | null) => items().findLast(item => item.contains(element)) ?? null;

export type Mark = {
  /** `false`: there is nowhere to go, and the key is left to the page, to scroll. */
  move: (step: 1 | -1) => boolean;
  /** Opens what is marked, when the focus is on it. `false`: the key is left to what has it. */
  open: () => boolean;
  drop: () => void;
  /** After the board is drawn again: the same item keeps the mark. */
  keep: () => void;
};

export function marker(): Mark {
  let marked: HTMLElement | null = null;
  /** A card folded or moved to another section is drawn anew: it is found by what it is of. */
  let card: string | undefined;

  const show = (item: HTMLElement) => {
    marked = item;
    card = item.dataset.card;
    if (!item.hasAttribute('tabindex')) item.tabIndex = -1;
    item.style.outline = '1px solid var(--color-border-emphasized)';
    item.style.outlineOffset = '-1px';
    if (!item.matches('[data-card]')) item.style.backgroundColor = 'var(--color-overlay-hover)';
    item.focus({preventScroll: true});
    item.addEventListener(
      'blur',
      () => {
        item.style.outline = item.style.outlineOffset = '';
        if (!item.matches('[data-card]')) item.style.backgroundColor = '';
      },
      {once: true},
    );
  };
  const drop = () => {
    marked = null;
    card = undefined;
  };

  return {
    move(step) {
      const all = items();
      const here = itemAt(document.activeElement);
      // Nothing is marked yet: the first that is in view.
      const next = here ? all[all.indexOf(here) + step] : (all.find(item => item.getBoundingClientRect().bottom > 0) ?? all[0]);
      if (!next) return false;
      show(next);
      next.scrollIntoView({block: 'nearest', inline: 'nearest'});
      // A digit right after this answers a card nobody has read.
      if (next.matches('[data-card]')) markMoved();
      return true;
    },
    open() {
      const item = document.activeElement as HTMLElement;
      // A card's own Enter goes to its field, and its buttons answer or take back.
      if (!item.matches(ITEMS) || item.matches('[data-card]')) return false;
      // Only what shows more: no other button, so nothing here answers, stops or deletes.
      const way = item.matches('a[href]') ? item : item.querySelector<HTMLElement>('a[href], [aria-expanded]');
      way?.click();
      return !!way;
    },
    drop,
    keep() {
      if (document.activeElement !== document.body) return;
      const item = marked?.isConnected ? marked : card ? document.querySelector<HTMLElement>(`[data-card="${CSS.escape(card)}"]`) : null;
      if (item) show(item);
    },
  };
}
