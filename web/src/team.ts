// The teams as the Agents and Kanban tabs name them (#1718). The hub says who stands under whom (`under` in `/board`).
import type {AgentRow} from './tables.ts';

export type Team = {words: string; wrong: string};
export type TeamRow = AgentRow & {team?: Team; children?: AgentRow[]};
type Asks = Record<string, {by: string}>;

const short = (id: string) => id.slice(id.lastIndexOf('/') + 1);
type Seats = {under?: Record<string, string>; state: {agents: Record<string, unknown>; roles?: Record<string, {lead?: string | null}>}};

/**
 * The seat `who` stands under, or `who`. An agent that is gone has none in `under`: the lead its
 * task or its role names stands for it.
 */
export function seatOf({under = {}, state}: Seats, who: string, taskLead?: string | null): string {
  const lead = state.agents[who] ? under[who] : (taskLead ?? state.roles?.[who]?.lead);
  return lead ? (under[lead] ?? lead) : who;
}

/** Whom a card names for `who`, and `member`, who is then in the details. */
export function named(board: Seats, who: string, taskLead?: string | null) {
  const head = seatOf(board, who, taskLead);
  return head === who ? {head: short(who), member: undefined} : {head: short(head), member: short(who)};
}

/** The one seat all of `agents` stand under, when none of them is that seat. */
export function foldsUnder(under: Record<string, string> = {}, agents: string[]): string | undefined {
  const [head, ...others] = new Set(agents.map(id => under[id]));
  return others.length ? undefined : head;
}

/** A quiet pane says nothing is wrong, and a question is waiting, not being stuck. */
const isStuck = (a: AgentRow) => (a.stuck ? !['waiting', 'question'].includes(a.stuck.cause) : a.state === 'blocked');

export function summary(members: AgentRow[], asks: Asks = {}): Team {
  const asked = new Set(Object.values(asks).map(ask => ask.by));
  const stuck = members.filter(isStuck);
  const waiting = members.filter(a => !isStuck(a) && (asked.has(a.id) || a.stuck?.cause === 'question'));
  const working = members.filter(a => !stuck.includes(a) && !waiting.includes(a) && a.state === 'working');
  const idle = members.length - stuck.length - waiting.length - working.length;
  const counts = [[working.length, 'working'], [waiting.length, 'waiting'], [idle, 'idle'], [stuck.length, 'stuck']] as const;
  const first = stuck[0];
  const found = members.flatMap(a => a.findings.filter(f => f.needsYou).map(f => `${short(a.id)}: ${f.label}`));
  return {
    words: [`team of ${members.length}`, ...counts.filter(([n]) => n).map(([n, word]) => `${n} ${word}`)].join(' · '),
    wrong: first ? `${short(first.id)}: ${first.stuck?.detail || first.stuck?.cause || 'blocked'}` : (found[0] ?? ''),
  };
}

/**
 * The rows of the top level, each lead with its team. `matched` is what the filter leaves: a team
 * with a match in it shows its matches and is named in `found`, to be opened while the filter holds.
 */
export function teams(all: AgentRow[], matched: AgentRow[], under: Record<string, string> = {}, asks?: Asks) {
  const isMatch = new Set(matched.map(a => a.id));
  const listed = new Set(all.map(a => a.id));
  const headOf = (a: AgentRow) => (listed.has(under[a.id]) ? under[a.id] : a.id);
  const members: Record<string, AgentRow[]> = {};
  for (const a of all) if (headOf(a) !== a.id) (members[headOf(a)] ??= []).push(a);
  const found: string[] = [];
  const rows = all.filter(a => headOf(a) === a.id).flatMap((head): TeamRow[] => {
    const team = members[head.id] ?? [];
    const hits = team.filter(a => isMatch.has(a.id));
    if (!isMatch.has(head.id) && !hits.length) return [];
    if (!team.length) return [head];
    if (hits.length && matched.length < all.length) found.push(head.id);
    return [{...head, team: summary(team, asks), children: hits.length ? hits : team}];
  });
  // The coordinator, then the leads, then an agent on its own; a team with something wrong comes first among the leads.
  const rank = (a: TeamRow) => (a.role.startsWith('root-coordinator') ? 0 : a.team?.wrong ? 1 : a.role.startsWith('domain-lead') ? 2 : 3);
  return {rows: rows.sort((a, b) => rank(a) - rank(b)), found};
}
