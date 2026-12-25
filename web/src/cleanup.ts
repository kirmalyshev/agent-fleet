// The task behind a repository row's "Set up cleanup" (#1902): one function writes its text and
// the one beside it reads the repository back, so the row finds its task whatever the wording
// after it becomes. No DOM here.
import type {Given, Started} from './board.ts';

const HEAD = 'Set up cleanup for the repository in';
/** A string as JSON writes it: a path may hold spaces and quotes. */
const QUOTED = '"(?:[^"\\\\]|\\\\.)*"';
const TASK = new RegExp(`^${HEAD} (${QUOTED}) on (${QUOTED})`);

export const cleanupTask = (host: string, path: string) =>
  `${HEAD} ${JSON.stringify(path)} on ${JSON.stringify(host)}: start one agent with the fleet's repository sample, to write its scripts as a draft pull request. ` +
  `Nothing is merged. If an agent is already at it, give this task to that agent.`;

export function cleanupOf(text: string): {host: string; path: string} | null {
  const found = TASK.exec(text);
  return found && {path: JSON.parse(found[1]) as string, host: JSON.parse(found[2]) as string};
}

/** What the hub's state says of a row: nothing open, with the coordinator, or with an agent. */
export type Cleanup = {at: 'offer'} | {at: 'coordinator'} | {at: 'agent'; agent: Started};

/** By the newest task of this repository; `sent` is newest first and bounded, as the hub sends it. */
export function cleanupState(sent: Given[], host: string, path: string): Cleanup {
  const task = sent.find(g => {
    const of = cleanupOf(g.text);
    return of?.host === host && of.path === path;
  });
  if (!task || task.state === 'dead' || task.outcome === 'done' || task.outcome === 'failed') return {at: 'offer'};
  const agent = task.agents?.find(a => a.state) ?? task.agents?.[0];
  return agent ? {at: 'agent', agent} : {at: 'coordinator'};
}
