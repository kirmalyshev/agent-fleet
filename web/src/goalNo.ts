// "Not a goal" (#2166): pressed with no question before it, and held by the hub with an Undo
// after it, as an answer in the Inbox is. Its states and moves are the answer's (`answers.ts`):
// here the card is a proposed goal, and the words are its own.
import {answerStore, pressId} from './answers.ts';
import {postPress} from './goalsPress.ts';
import {load, TOKEN} from './storage.ts';

export const notGoal = answerStore({
  async post({ask: goal, press}) {
    const reply = await postPress(load(TOKEN)!, {do: 'close', goal, outcome: 'dropped', hold: true, press});
    if (!reply.ok) throw new Error(reply.error);
    // A hub that does not hold has written it: no Undo to offer.
    return reply.held && reply.until ? {kind: 'held', held: reply.held, until: reply.until} : {kind: 'sent'};
  },
  async undo(goal, held) {
    const reply = await postPress(load(TOKEN)!, {do: 'take-back', goal, held, press: pressId()});
    if (reply.ok) return {kind: 'undone'};
    if (reply.conflict) return {kind: 'late'};
    throw new Error(reply.error);
  },
});

/** A press that failed keeps its id, so a hub that did take it takes it once. */
export function sayNotAGoal(goal: string, words: string) {
  const was = notGoal.get()[goal];
  notGoal.press({ask: goal, press: was?.phase === 'failed' ? was.press : pressId(), answer: words, approve: false});
}
