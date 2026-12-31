// Agents at rest and the work nobody has (#2576): the words of the Agents page. Who is in which
// number and why one rests is the hub's (src/idle_work/page.rs); nothing is decided here.
import {plural} from './fleet.ts';
import {shortId} from './findings.ts';
import {webUrl} from './inbox.ts';

export type AtRest = {
  agents: Record<string, {kind: 'waits' | 'free' | 'unexplained' | 'full' | 'over' | 'lead'; why?: string}>;
  counts: Record<'up' | 'working' | 'blocked' | 'waits' | 'free' | 'unexplained' | 'full' | 'over' | 'leads' | 'unknown', number>;
  /** `issues`: open issues are counted too. `unread`: repositories whose issues were not read. */
  nobody: {n: number; issues: boolean; unread?: string[]; next: {name: string; title: string; url?: string}[]};
  /** Which quota keeps a new agent from starting, and when it ends at the pace of the last day; with
   * `lasts` it is just enough for those at work and `ends` is its reset. */
  no_new?: {window: string; ends: string; lasts?: boolean; room?: number};
};
type Agents = Record<string, {since?: string}>;
type Roles = Record<string, {lead?: string | null}>;

/** The state's word in an agent's row; `undefined`: the state itself says it. */
export function restWord(rest: AtRest | undefined, id: string): string | undefined {
  const row = rest?.agents[id];
  switch (row?.kind) {
    case 'waits': return row.why;
    case 'free': return 'free';
    case 'unexplained': return 'no reason known';
    case 'full': return 'finished: its context is full';
    case 'over': return 'finished: its work is over';
    default: return undefined;
  }
}

const is = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

/** Who is up and doing what, then how much has nobody. A number that is 0 is left out. */
export function restSummary({counts: c, nobody}: AtRest): string {
  const finished = c.full + c.over;
  const said = [
    c.working && `${c.working} working`,
    c.blocked && `${c.blocked} blocked`,
    c.waits && `${is(c.waits, 'waits', 'wait')} with a reason`,
    c.free && `${c.free} free`,
    c.unexplained && `${is(c.unexplained, 'stands', 'stand')} with no reason known`,
    finished && `${is(finished, 'is', 'are')} finished${c.over ? '' : ' (context full)'}`,
    c.unknown && `${c.unknown} not known`,
  ].filter(Boolean).join(', ');
  const leads = c.leads ? `${plural(c.leads, 'lead')} idle` : '';
  const who = [said, leads].filter(Boolean).join(said ? ' and ' : '');
  const work = nobody.n ? ` ${plural(nobody.n, 'task')} ${nobody.n === 1 ? 'has' : 'have'} nobody${nobody.issues && !nobody.unread?.length ? '' : ' (issues not read)'}.` : '';
  return `${c.up} up: ${who}.${work}`;
}

/** Who could take a task, the longest at rest first. */
export function freeAgents(rest: AtRest, agents: Agents, roles: Roles = {}, now = Date.now()) {
  return Object.keys(rest.agents)
    .filter(id => rest.agents[id].kind === 'free')
    .map(id => ({id, lead: roles[id]?.lead ? shortId(roles[id].lead) : undefined, ms: now - Date.parse(agents[id]?.since ?? '')}))
    .sort((a, b) => b.ms - a.ms)
    .map(({id, lead, ms}) => ({id, name: shortId(id), lead, rested: Number.isFinite(ms) ? long(ms) : undefined}));
}

function long(ms: number): string {
  const min = Math.max(0, Math.floor(ms / 60e3));
  if (min < 60) return `${min} min`;
  return min < 48 * 60 ? `${Math.floor(min / 60)} h` : `${Math.floor(min / 1440)} days`;
}

/** The first pieces, by the names people use: `shop#61`. Only a web address becomes a link. */
export const nextPieces = ({nobody}: AtRest) =>
  nobody.next.map(p => ({...p, name: p.name.replace(/^task:/, '').replace(/^[^/#]+\/(?=[^/]+#\d+$)/, ''), url: p.url && webUrl(p.url) ? p.url : undefined}));

/** Why no new agent starts now. */
export function noNewAgent({no_new: q}: AtRest, hasFree: boolean, timeZone?: string): string | undefined {
  if (!q) return undefined;
  const at = new Date(q.ends);
  const day = at.toLocaleDateString('en-GB', {day: 'numeric', month: 'long', timeZone});
  const time = at.toLocaleTimeString('en-GB', {hour: '2-digit', minute: '2-digit', timeZone});
  const quota = q.window === 'week' || q.window === 'day' ? `the ${q.window}\u2019s quota` : 'the quota';
  const instead = hasFree ? ' A free one takes the next task only in place of other work.' : '';
  if (q.lasts) return `No new agent now: ${quota} is just enough for those at work until it resets ${day}, ${time}.${instead}`;
  const room = q.room === undefined ? '' : ` (the machine has room for ${q.room})`;
  return `No new agent now: at the pace of the last day ${quota} ends ${day}, ${time}${room}.${instead}`;
}
