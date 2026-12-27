// Invented messages to and from another fleet.
import type {PeerTell} from '../src/across.ts';

export const acrossAt = (minutes: number) => new Date(Date.now() - minutes * 60_000).toISOString();

const tell = (from: string, to: string, kind: string, n: number, minutes: number, state: PeerTell['phase']['state'], text: string): PeerTell => ({
  from, to, kind, ref: `acme/widgets#${n}`, text, since: acrossAt(minutes),
  phase: state === 'sent' ? {state} : {state, at: acrossAt(Math.min(minutes, 60))},
});
const LEAD = 'agent:studio/shop/lead';
const DOCS = 'agent:studio/shop/docs-writer';

export const ACROSS: Record<string, PeerTell> = {
  late: tell(LEAD, 'peer:garage/api-lead', 'ASK', 41, 120, 'read', 'Which schema does the importer expect for dates?'),
  asked: tell('peer:garage/coordinator', 'coordinator', 'QUESTION', 57, 6, 'delivered', 'Can you hold the release until the fix is in? See https://example.com/notes and tell us by noon, so that the second importer run does not start against the old schema.'),
  failed: tell(DOCS, 'peer:garage/importer', 'BLOCKED', 44, 300, 'failed', 'Blocked on the shared fixture, can you push it?'),
  unread: tell(DOCS, 'peer:garage/api-lead', 'INFO', 57, 1, 'sent', 'The token format changed, see the issue.'),
  answer: tell('peer:garage/api-lead', LEAD, 'ANSWER', 38, 180, 'read', 'Yes, ISO 8601 with a zone.'),
  answered: tell(LEAD, 'peer:garage/api-lead', 'ASK', 38, 240, 'answered', 'Is the staging import still running?'),
};
