// What came of a task given on the board (#1535): its agents as a tree, and a word for each and
// for the whole. No DOM here.
import type {Given, Started} from './board.ts';

export type Says = {word: string; hue: 'gray' | 'yellow' | 'orange' | 'blue' | 'green' | 'red'};

const SENT: Record<Given['state'], Says> = {
  sent: {word: 'Sent', hue: 'gray'},
  late: {word: 'Not delivered', hue: 'orange'},
  delivered: {word: 'Delivered', hue: 'blue'},
  read: {word: 'Read by the coordinator', hue: 'green'},
  dead: {word: 'Not read', hue: 'red'},
};

/** The whole task: what came of the work once an agent is on it, else how far the tell got. */
export function taskSays({state, outcome}: Pick<Given, 'state' | 'outcome'>): Says {
  if (outcome === 'done') return {word: 'Done', hue: 'green'};
  if (outcome === 'failed') return {word: 'Failed', hue: 'red'};
  if (outcome === 'working') return {word: 'Working', hue: 'yellow'};
  if (outcome === 'answered') return {word: 'Answered', hue: 'green'};
  return SENT[state];
}

/** An agent: what came of its tasks here, else what it is doing now. */
export function agentSays({state, tasks}: Pick<Started, 'state' | 'tasks'>): Says {
  if (tasks.some(t => t.state === 'failed' || t.state === 'canceled')) return {word: 'failed', hue: 'red'};
  if (tasks.length && tasks.every(t => t.state === 'completed')) return {word: 'done', hue: 'green'};
  // Queued, retired or gone: the board cannot tell which.
  if (!state) return {word: 'not up', hue: 'gray'};
  return {word: state, hue: state === 'working' ? 'yellow' : state === 'blocked' ? 'red' : 'gray'};
}

/** Each agent under the one that linked it, with its depth; the coordinator's own at the top. */
export function startedTree(agents: Started[]): {agent: Started; depth: number}[] {
  const ids = new Set(agents.map(a => a.id));
  const seen = new Set<string>();
  const rows: {agent: Started; depth: number}[] = [];
  const add = (agent: Started, depth: number) => {
    if (seen.has(agent.id)) return;
    seen.add(agent.id);
    rows.push({agent, depth});
    for (const child of agents) if (child.by === agent.id) add(child, depth + 1);
  };
  for (const agent of agents) if (!ids.has(agent.by)) add(agent, 0);
  // Two that name each other would be under no root: listed all the same.
  for (const agent of agents) add(agent, 0);
  return rows;
}
