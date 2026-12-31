// How the Tasks tab is looked at: its filters and its order, and both in the page's address (#1749).

export const SORT_KEYS = ['id', 'title', 'state', 'owner', 'blockers', 'since'] as const;
export type SortKey = (typeof SORT_KEYS)[number];
export const FACETS = ['state', 'owner', 'project'] as const;
export type Facet = (typeof FACETS)[number];

/** A facet keeps the tasks with any of its values, all of them when it has none. `q` is the text filter. */
export type TaskView = Record<Facet, string[]> & {/** The one task the address names. */ task?: string; q: string; sort: {key: SortKey; isDescending: boolean} | null};

/** A task state's word on the board, where the program's own would not do. */
export const stateWord = (state: string) => (state === 'submitted' ? 'Not started' : state);

/** The owner filter's value for a task with no owner. */
export const NO_OWNER = '-';

export const NO_VIEW: TaskView = {state: [], owner: [], project: [], q: '', sort: null};

const isSortKey = (key: string): key is SortKey => SORT_KEYS.includes(key as SortKey);

/** What `#tasks/<query>` says, such as `state=working&sort=-since`; what it does not know is left out. */
export function readView(query: string | null): TaskView {
  const params = new URLSearchParams(query ?? '');
  const sort = params.get('sort') ?? '';
  const key = sort.replace(/^-/, '');
  return {
    state: params.getAll('state'),
    owner: params.getAll('owner'),
    project: params.getAll('project'),
    q: params.get('q') ?? '',
    ...(params.get('task') && {task: params.get('task')!}),
    sort: isSortKey(key) ? {key, isDescending: sort.startsWith('-')} : null,
  };
}

/** The Tasks tab's address for a view, without the `#`. */
export function viewAddress(view: TaskView): string {
  const params = new URLSearchParams();
  if (view.task) params.set('task', view.task);
  for (const facet of FACETS) for (const value of view[facet]) params.append(facet, value);
  if (view.q) params.set('q', view.q);
  if (view.sort) params.set('sort', `${view.sort.isDescending ? '-' : ''}${view.sort.key}`);
  const query = params.toString();
  return query ? `tasks/${query}` : 'tasks';
}

/** The last view looked at, for as long as the page lives: what the menu's Tasks link leads back to. */
let kept = 'tasks';

/** The text filter is left out: it is every tab's, and stays on its own. */
export const keepView = (query: string | null) => void (kept = viewAddress({...readView(query), q: '', task: undefined}));

export const taskAddress = (id: string) => `#tasks/task=${encodeURIComponent(id)}`;

/** Where a link to a tab leads, without the `#`. */
export const tabAddress = (tab: string) => (tab === 'tasks' ? kept : tab);
