// The First steps of an empty board (#1899). No DOM here.
import type {Board} from './board.ts';
import type {Command} from './inbox.ts';

export type Step = {title: string; done: boolean; hint?: string; command?: Command};

/** The steps while one is open; none for a fleet that had them all, or a hub that sends none. */
export function firstSteps({state: s, given}: Board): Step[] {
  const done = s.first_steps;
  if (!done || (done.machine && done.repository && done.coordinator && done.agent)) return [];
  const hosts = Object.entries(s.hosts as Record<string, {repos?: string[]}>);
  const repo = hosts.flatMap(([, h]) => h.repos ?? [])[0];
  // `agent:<host>/<session>/<name>`: the person's own id sits beside the coordinator's.
  const beside = given?.coordinator?.split('/').slice(0, 2).join('/');
  const setup = {command: 'agent-fleet setup'};
  const step = (title: string, isDone: boolean, how: Omit<Step, 'title' | 'done'>): Step => (isDone ? {title, done: true} : {title, done: false, ...how});
  return [
    step('This machine reports', done.machine, {command: setup}),
    step('A repository is connected', done.repository, {hint: "In the repository's checkout:", command: setup}),
    step('The coordinator is up', done.coordinator, {command: setup}),
    step('The first agent has been started', done.agent, {
      hint: beside
        ? "Press Start new and say what you want, or start one on an issue yourself. Put the issue's number for ISSUE."
        : 'Possible once the coordinator is up.',
      command: beside ? {command: `agent-fleet spawn ${repo ?? 'OWNER/NAME'}#ISSUE --as ${beside}/me`} : undefined,
    }),
  ];
}
