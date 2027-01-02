// What the person writes about a task, under a report of the coordinator's (#3251), or to the lead
// on a goal's page (#2918): whom it goes
// to, what was asked and written before, and the press that sends it. No DOM, no React.
import type {Given} from './board.ts';

/** What the words are about: a task, a text handed to the coordinator, or a goal, by its id. */
export type About = {task: string} | {given: string} | {goal: string};

/** Who gets the words: the task's owner when it is up, else its lead, else the coordinator. */
export type To = {agent: string; as: 'owner' | 'lead' | 'coordinator'};

/** A question of the task. With no `answer` it is open; `you`: it waits for the person. */
export type Asked = {id: string; question: string; by: string; since?: string; you?: boolean; answer?: string; at?: string; /** Absent: the person. */ answeredBy?: string};

/** What the person wrote before, for as long as the fleet keeps a message; a goal's page has older
 *  ones too, with no `state`: nobody knows it any more. */
export type SaidBefore = {id: string; text: string; to: string; since: string; state?: Given['state']};

/** A `goal said` of a lead, on the goal's page. */
export type Answer = {id: string; by: string; text: string; at: string};

/** `GET /board/say`. `to`: nobody is up where it is null. `answers` and `older` come for a goal. */
export type Talk = {to: To | null; questions: Asked[]; said: SaidBefore[]; /** Why older questions, or a goal's answers, are missing: the hub still reads its log, or cannot. */ missing?: string; answers?: Answer[]; /** More was said than is here. */ older?: boolean};

export const talkPath = (about: About) => `/board/say?${new URLSearchParams(about as Record<string, string>)}`;

const short = (agent: string) => agent.split('/').pop() ?? agent;

/** The name in a sentence. */
export const nameOf = ({agent, as}: To) => (as === 'coordinator' ? 'the coordinator' : short(agent));

/** Both sides of a goal's talk, the oldest first. */
export const thread = ({said, answers = []}: Talk): ({you: SaidBefore; at: string} | {lead: Answer; at: string})[] =>
  [...said.map(you => ({you, at: you.since})), ...answers.map(lead => ({lead, at: lead.at}))].sort((a, b) => Date.parse(a.at) - Date.parse(b.at));

/** Said under the field before anything is sent. */
export function goesTo(to: To | null, about?: About): string {
  if (!to) return 'Nobody is up to read it: no owner, no lead and no coordinator. What you type is kept.';
  if (about && 'goal' in about) {
    if (to.as === 'lead') return `Goes to ${short(to.agent)}, the lead. Its answer comes here.`;
    return 'Goes to the coordinator, as nobody else leads this goal now. The answer comes as a report in the Inbox.';
  }
  if (to.as === 'owner') return `Goes to ${short(to.agent)}, who has this task. An answer comes as a card, or in its pane.`;
  if (to.as === 'lead') return `Goes to ${short(to.agent)}, the lead: nobody at work on the task is up. An answer comes as a card, or in its pane.`;
  return 'Goes to the coordinator. The answer comes as a report in the Inbox.';
}

/** Said once it has gone: also that it went to another than the page had shown. */
export const wentTo = (to: To, shown: string) => `Sent to ${nameOf(to)}${to.agent === shown ? '' : `, as ${short(shown)} no longer has it or is not up`}.`;

/** How far a message got, in words. */
export const ARRIVED: Record<Given['state'], string> = {
  sent: 'sent, not delivered yet',
  late: 'not delivered yet, longer than it should take',
  delivered: 'delivered',
  read: 'read',
  dead: 'not read: the fleet gave it back to the coordinator',
};

/** One message, from the button to the hub's word: a word on another press changes nothing. */
export type Saying =
  | {at: 'idle'}
  | {at: 'sending'; press: string; text: string; shown: string}
  | {at: 'failed'; press: string; text: string; shown: string; error: string}
  | {at: 'sent'; to: To; /** Whom the page had named. */ shown: string};

export type Reply = {ok: true; to: To} | {ok: false; error: string};

/** `null`: not taken. The same words again are the same press, so the hub takes them once. */
export function said(was: Saying, text: string, shown: string, id: () => string): Extract<Saying, {at: 'sending'}> | null {
  if (was.at === 'sending' || !text) return null;
  const isAgain = was.at === 'failed' && was.text === text;
  return {at: 'sending', press: isAgain ? was.press : id(), text, shown};
}

export function heard(was: Saying, press: string, reply: Reply): Saying {
  if (was.at !== 'sending' || was.press !== press) return was;
  return reply.ok ? {at: 'sent', to: reply.to, shown: was.shown} : {...was, at: 'failed', error: reply.error};
}

export async function postSay(token: string, body: About & {press: string; text: string}): Promise<Reply> {
  let reply: Response;
  try {
    reply = await fetch('/board/say', {
      method: 'POST',
      headers: {Authorization: `Bearer ${token}`, 'Content-Type': 'application/json'},
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(30_000),
    });
  } catch {
    return {ok: false, error: 'The hub did not answer.'};
  }
  const got = (await reply.json().catch(() => null)) as {to?: To; error?: string} | null;
  return reply.ok && got?.to ? {ok: true, to: got.to} : {ok: false, error: got?.error ?? `The hub answered ${reply.status}.`};
}
