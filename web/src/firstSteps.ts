// The First steps of an empty board (#1899). No DOM here.
import type {Board} from './board.ts';
import type {Command} from './inbox.ts';

type How = {hint?: string; command?: Command};
export type Step = {title: string; done: boolean} & How;

/**
 * The steps while one is open; none for a fleet that had them all, or a hub that sends none. Only
 * the first open one says how, so there is one command on the screen. `hasField`: the Inbox is the
 * prompt, with no Start new button.
 */
export function firstSteps({state: s, given}: Board, hasField: boolean): Step[] {
  const done = s.first_steps;
  if (!done || (done.machine && done.repository && done.coordinator && done.agent)) return [];
  const setup: How = {hint: done.repository ? undefined : "In the repository's checkout:", command: {command: 'agent-fleet setup'}};
  const agent = (): How => {
    // `agent:<host>/<session>/<name>`: the person's own id sits beside the coordinator's.
    const beside = given?.coordinator?.split('/').slice(0, 2).join('/');
    // It was up once and is not now: the same command brings it back.
    if (!beside) return {hint: 'No coordinator is up now.', command: {command: 'agent-fleet setup'}};
    const repo = Object.values(s.hosts as Record<string, {repos?: string[]}>).flatMap(h => h.repos ?? [])[0];
    const say = hasField ? 'Write what you want in the field above' : 'Press Start new and say what you want';
    return {
      hint: `${say}, or start one on an issue yourself. Put the issue's number for ISSUE.`,
      command: {command: `agent-fleet spawn ${repo ?? 'OWNER/NAME'}#ISSUE --as ${beside}/me`},
    };
  };
  const all: [string, boolean, () => How][] = [
    ['This machine reports', done.machine, () => setup],
    ['A repository is connected', done.repository, () => setup],
    ['The coordinator is up', done.coordinator, () => setup],
    ['The first agent has been started', done.agent, agent],
  ];
  const next = all.findIndex(([, isDone]) => !isDone);
  return all.map(([title, isDone, how], i) => ({title, done: isDone, ...(i === next && how())}));
}
