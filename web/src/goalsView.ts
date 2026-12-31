// The Goals tab's own reading of its address and of times. No DOM here.

/** What `#goals/<card>` shows. */
export type Route = {page: 'projects'; /** Shown from this project's heading on. */ at?: string} | {page: 'leads'} | {page: 'map'} | {page: 'order'} | {page: 'proposals'; project: string} | {page: 'goal'; id: string} | {page: 'history'; id: string} | {page: 'none'; project: string} | {page: 'decisions'; project: string; /** Open at the leads' own. */ isByLeads?: true} | {page: 'notes'};
export function route(card: string | null): Route {
  if (card === 'leads') return {page: 'leads'};
  if (card?.startsWith('of/')) return {page: 'projects', at: card.slice('of/'.length)};
  if (card === 'map') return {page: 'map'};
  if (card === 'order') return {page: 'order'};
  if (card === 'notes') return {page: 'notes'};
  if (card?.startsWith('proposals/')) return {page: 'proposals', project: card.slice('proposals/'.length)};
  if (card?.startsWith('none/')) return {page: 'none', project: card.slice('none/'.length)};
  if (card?.startsWith('decisions/')) {
    const project = card.slice('decisions/'.length);
    return project.endsWith('/leads') ? {page: 'decisions', project: project.slice(0, -'/leads'.length), isByLeads: true} : {page: 'decisions', project};
  }
  if (!card?.startsWith('goal:')) return {page: 'projects'};
  return card.endsWith('/history') ? {page: 'history', id: card.slice(0, -'/history'.length)} : {page: 'goal', id: card};
}

export const goalAddress = (id: string) => `#goals/${id}`;
/** The address of a project's work with no goal. */
export const noGoalAddress = (project: string) => `#goals/none/${encodeURIComponent(project)}`;
/** The address of a project's goals. */
export const projectAddress = (project: string) => `#goals/of/${encodeURIComponent(project)}`;
/** The address of the work proposed in a project. */
export const proposalsAddress = (project: string) => `#goals/proposals/${encodeURIComponent(project)}`;
/** The address of the rules of a project's repository. */
export const rulesAddress = (project: string) => `#rules/${encodeURIComponent(project)}`;
export const short = (agent: string) => agent.split('/').pop() ?? agent;

/** A time in its largest unit: `25m`, `5h`, `2d`. */
export function brief(at: string, now: number): string {
  const m = Math.max(0, Math.floor((now - Date.parse(at)) / 60_000));
  return m < 60 ? `${m}m` : m < 1440 ? `${Math.floor(m / 60)}h` : `${Math.floor(m / 1440)}d`;
}
export const ago = (at: string, now: number) => `${brief(at, now)} ago`;
/** `brief` in words, for a sentence: "12 min", "3 h", "2 d". */
export const spelled = (at: string, now: number) => brief(at, now).replace(/(?=[mhd]$)/, ' ').replace(/m$/, 'min');
export const day = (at: string) => new Date(at).toLocaleString('en-GB', {day: 'numeric', month: 'short'});
export const dayTime = (at: string) => new Date(at).toLocaleString('en-GB', {day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit'});

export const plural = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

/** The first sentence of a long goal is its heading; the rest is text under it. */
export function headed(text: string): {head: string; rest: string} {
  const cut = text.length > 110 ? /^(.{20,110}?[.:;])\s+/.exec(text) : null;
  return cut
    ? {head: cut[1].replace(/[:;]$/, '.'), rest: text.slice(cut[0].length).replace(/^./, c => c.toUpperCase())}
    : {head: text, rest: ''};
}

export function matches(filter: string, ...words: (string | undefined)[]): boolean {
  const wanted = filter.trim().toLowerCase();
  return !wanted || words.join(' ').toLowerCase().includes(wanted);
}
