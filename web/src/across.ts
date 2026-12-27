// The messages to and from another fleet (#2570), as the Doorbells tab shows them.
import {shortId} from './findings.ts';
import {dayTime} from './goalsView.ts';

export type PeerTell = {
  from: string; to: string; kind: string; ref: string; text: string; since: string;
  phase: {state: 'sent' | 'delivered' | 'read' | 'answered' | 'failed'; at?: string};
};
/** Another hub some of them are with; `since`: when its link went down, where the hub saw it go. */
export type PeerLink = {name: string; connected: boolean; since?: string};
export type AcrossRow = PeerTell & {key: string};

/** Most rows under the failed and the unanswered ones. */
export const REST_ROWS = 20;
const RECENT_MS = 24 * 3600 * 1000;

export const isQuestion = (t: PeerTell) => ['ASK', 'QUESTION', 'BLOCKED'].includes(t.kind);
const waits = (t: PeerTell) => isQuestion(t) && t.phase.state !== 'answered' && t.phase.state !== 'failed';
/** Came from the other fleet, so who is to act on it is here. */
const isIncoming = (t: PeerTell) => t.from.startsWith('peer:');
export const waitsHere = (t: PeerTell) => isIncoming(t) && waits(t);

/** An address as a person says it: `peer:studio/api-lead` is "api-lead at studio". */
export function person(address: string): string {
  const [, fleet, name] = /^peer:([^/]+)\/(.+)$/.exec(address) ?? [];
  return name ? `${name} at ${fleet}` : shortId(address);
}

/** Where a ref of the form `owner/repo#12` leads; any other ref is words only. */
export const refLink = (ref: string) =>
  /^[\w.-]+\/[\w.-]+#\d+$/.test(ref) ? `https://github.com/${ref.replace('#', '/issues/')}` : null;

/**
 * What failed first, then the questions nobody answered, both the oldest first; then what is not
 * read and what was read or answered in the last day, the newest first, `REST_ROWS` at most.
 */
export function acrossRows(tells: Record<string, PeerTell>, match: (t: PeerTell) => boolean, now: number) {
  const all = Object.entries(tells).map(([key, t]) => ({key, ...t}));
  const older = (a: AcrossRow, b: AcrossRow) => Date.parse(a.since) - Date.parse(b.since);
  const failed = all.filter(t => t.phase.state === 'failed').sort(older);
  const waiting = all.filter(waits).sort(older);
  const unread = (t: AcrossRow) => t.phase.state === 'sent' || t.phase.state === 'delivered';
  const rest = all
    .filter(t => t.phase.state !== 'failed' && !waits(t) && (unread(t) || now - Date.parse(t.phase.at ?? t.since) <= RECENT_MS))
    .sort((a, b) => Number(unread(b)) - Number(unread(a)) || older(b, a));
  const shown = rest.filter(match);
  return {
    rows: [...failed.filter(match), ...waiting.filter(match), ...shown.slice(0, REST_ROWS)],
    isCut: shown.length > REST_ROWS,
    waiting: waiting.length,
    failed: failed.length,
  };
}

/** The line under the title, counted over all of them, whatever the filter shows. */
export function acrossLine(waiting: number, failed: number, any = true): string {
  if (!any) return 'Messages to and from another fleet. No message yet.';
  const asked = waiting === 0 ? 'Nothing waits for an answer' : waiting === 1 ? '1 question waits for an answer' : `${waiting} questions wait for an answer`;
  return `Messages to and from another fleet. ${asked}${failed ? `, ${failed} did not arrive` : ''}.`;
}

/** When a link went down: the time, and the day too when that was not today. */
const downAt = (since: string, now: number) => {
  const at = new Date(since);
  return at.toDateString() === new Date(now).toDateString() ? at.toTimeString().slice(0, 5) : dayTime(since);
};

export function linkLine({name, connected, since}: PeerLink, now = Date.now()): string {
  if (connected) return `${name}: connected`;
  return since ? `${name}: not connected since ${downAt(since, now)}` : `${name}: not connected`;
}
