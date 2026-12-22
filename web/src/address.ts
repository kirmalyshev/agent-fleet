export const TABS = ['inbox', 'kanban', 'tree', 'agents', 'worktrees', 'tasks', 'resources', 'findings', 'flow', 'doorbells', 'hosts'] as const;
export type Tab = (typeof TABS)[number];

/** The tabs on this page (#1253), which is all of them; `src/board.html` names the same. */
export const MOVED: readonly Tab[] = ['inbox', 'kanban', 'tree', 'agents', 'worktrees', 'tasks', 'resources', 'findings', 'flow', 'doorbells', 'hosts'];

/** Where a tab that has not moved is. A token rides along only when the browser could not keep it. */
export const oldPage = (tab: Tab, token: string | null = null) => `/?old#tab=${tab}${token ? `&token=${encodeURIComponent(token)}` : ''}`;

const isTab = (value: string | null | undefined): value is Tab => TABS.includes(value as Tab);

/** What the page's address says. `replace` is the address to put in its place, without a history entry. */
export type Address = {tab: Tab; card: string | null; token: string | null; replace: string | null};

/**
 * Every tab has its address, `#tree`, and every Inbox card, `#inbox/<ask id>`. `agent-fleet ui`
 * opens `#token=…` and the hub's new-ask link is `#tab=inbox&token=…`: a token is read once and
 * replaced, so it never stays in an address, a copied link or a history entry. `saved` is the tab
 * shown last, Inbox in a browser that has shown none; an address that names no tab, or a damaged one, opens Inbox.
 */
export function readAddress(hash: string, saved: string | null): Address {
  const raw = hash.replace(/^#/, '');
  const last = isTab(saved) ? saved : 'inbox';
  if (!raw) return {tab: last, card: null, token: null, replace: `#${last}`};
  if (/(^|&)(token|tab)=/.test(raw)) {
    const params = new URLSearchParams(raw);
    const named = params.get('tab');
    const tab = isTab(named) ? named : named === null ? last : 'inbox';
    return {tab, card: null, token: params.get('token') || null, replace: `#${tab}`};
  }
  let text = '';
  try {
    text = decodeURIComponent(raw);
  } catch {
    // Damaged, such as `#%`: no tab.
  }
  const [tab, ...card] = text.split('/');
  if (!isTab(tab)) return {tab: 'inbox', card: null, token: null, replace: '#inbox'};
  return {tab, card: card.join('/') || null, token: null, replace: null};
}
