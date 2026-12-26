// What the command menu finds: the tabs, what the board can do, and the agents, tasks and
// questions the page already has. No DOM here.
import type {Tab} from './address.ts';
import {taskState, type Board} from './board.ts';
import {codeParts} from './findings.ts';
import {headingOf} from './inbox.ts';
import {keyFor, type Key} from './keys.ts';

export type Go = {kind: 'tab'; tab: Tab} | {kind: 'agent'; name: string} | {kind: 'talk'; key: string} | {kind: 'task'; code: string} | {kind: 'question'; id: string} | {kind: 'theme'} | {kind: 'sign-out'};
export type Command = {id: string; label: string; detail?: string; group: string; go: Go; key?: Key};

export type Views = Record<Tab, {label: string}>;

/** A search shows no more: the list is drawn whole. */
const MOST = 50;

export function commands(board: Board | null, views: Views, nextMode: 'light' | 'dark', talk: {key: string; name: string; detail?: string}[] = []): Command[] {
  const tabs = (Object.keys(views) as Tab[])
    .filter(tab => tab !== 'more' && (tab !== 'goals' || !!board?.goals))
    .map((tab): Command => ({id: `tab:${tab}`, label: views[tab].label, group: 'Go to', go: {kind: 'tab', tab}, key: keyFor('go', tab)}));
  const actions: Command[] = [
    {id: 'do:theme', label: `Switch to ${nextMode} mode`, group: 'Actions', go: {kind: 'theme'}},
    {id: 'do:sign-out', label: 'Sign out', group: 'Actions', go: {kind: 'sign-out'}},
  ];
  // Ahead of the Agents group, so a name and Enter on Panes opens its pane.
  const talks = talk.map(({key, name, detail}): Command => ({id: `talk:${key}`, label: name, detail, group: 'Panes', go: {kind: 'talk', key}}));
  if (!board) return [...tabs, ...actions, ...talks];
  const tasks = board.state.tasks as Record<string, {title?: string; phase?: {kind: string}; state?: string}>;
  const questions = (board.inbox ?? [])
    .filter(item => !item.answer)
    .map((item): Command => ({id: `question:${item.id}`, label: codeParts(headingOf(item.id, item.ask, tasks)).join(''), detail: item.ask.by.split('/').pop(), group: 'Questions', go: {kind: 'question', id: item.id}}));
  const agents = Object.keys(board.state.agents).map((id): Command => {
    const name = id.split('/').pop()!;
    return {id, label: name, detail: (board.state.agents[id] as {host?: string}).host, group: 'Agents', go: {kind: 'agent', name}};
  });
  const work = Object.entries(tasks).map(([id, task]): Command => {
    const code = id.replace(/^task:/, '');
    return {id, label: task.title || code, detail: [code, taskState(task)].filter(Boolean).join(' · '), group: 'Tasks', go: {kind: 'task', code}};
  });
  return [...tabs, ...actions, ...talks, ...questions, ...agents, ...work];
}

/** What shows before anything is typed: where one can go and what one can do. */
export const first = (all: Command[]) => all.filter(c => c.group === 'Go to' || c.group === 'Actions');

/** Every word typed is somewhere in the name or beside it. The closest names come first. */
export function search(all: Command[], query: string): Command[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  if (!words.length) return first(all);
  const hits = all.filter(c => {
    const text = `${c.label} ${c.detail ?? ''} ${c.group}`.toLowerCase();
    return words.every(word => text.includes(word));
  });
  // A name that begins with what was typed, then one that holds it as typed, then the rest.
  const typed = words.join(' ');
  const rank = (c: Command) => (c.label.toLowerCase().startsWith(typed) ? 2 : c.label.toLowerCase().includes(typed) ? 1 : 0);
  const groups = [...new Set(hits.map(c => c.group))];
  return hits.sort((a, b) => rank(b) - rank(a) || groups.indexOf(a.group) - groups.indexOf(b.group)).slice(0, MOST);
}
