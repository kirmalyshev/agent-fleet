export const TABS = ['inbox', 'goals', 'panes', 'kanban', 'tree', 'agents', 'rules', 'worktrees', 'tasks', 'resources', 'findings', 'stats', 'flow', 'doorbells', 'hosts', 'more'] as const;
export type Tab = (typeof TABS)[number];

const isTab = (value: string | null | undefined): value is Tab => TABS.includes(value as Tab);

/** What the page's address says. `replace` is the address to put in its place, without a history entry. */
export type Address = {tab: Tab; card: string | null; token: string | null; replace: string | null};

/**
 * Every tab has its address, `#tree` (and `#more`, the phone's page of the rest), every Inbox card, `#inbox/<ask id>`,
 * and the Tasks tab's filters and order, `#tasks/state=working&sort=-since` (`taskView.ts`). `agent-fleet ui`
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
  // What links to a project's rules say, from before Rules had a tab of its own.
  if (tab === 'goals' && card[0] === 'rules' && card[1]) {
    const project = card.slice(1).join('/');
    return {tab: 'rules', card: project, token: null, replace: `#rules/${encodeURIComponent(project)}`};
  }
  // The Tasks tab's is a query, which decodes its own values: an encoded `&` must stay one.
  const rest = tab === 'tasks' ? raw.split('/').slice(1) : card;
  return {tab, card: rest.join('/') || null, token: null, replace: null};
}
