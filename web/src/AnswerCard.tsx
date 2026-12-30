// The answer to one question as a phone takes it (#1504): the options, and under
// them a field for a note or an answer of one's own. Another view of what an Inbox card does: the
// presses and the drafts are the Inbox's (`answers.ts`).
import {VStack} from '@astryxdesign/core/Layout';
import {FIELD} from './Attach.tsx';
import {isUploading} from './attach.ts';
import {type Item} from './inbox.ts';
import {type Card as Kept} from './inboxStore.ts';
import {MergeChoice, NoteBox, Options, PressOne, Reply, type Actions} from './tabs/Inbox.tsx';

export function AnswerCard({item, kept, actions}: {item: Item; kept: Kept; actions: Actions}) {
  return (
    kept.note !== undefined ? (
      <NoteBox item={item} kept={kept} actions={actions} />
    ) : (
      <VStack gap={2}>
        <PressOne item={item} kept={kept} />
        {item.merge ? <MergeChoice item={item} kept={kept} actions={actions} /> : <Options item={item} current={item.answer?.answer} isDisabled={isUploading(kept.files)} onChoose={option => actions.choose(item, option)} />}
        {/* It grows, and a phone's keyboard leaves little room. */}
        <Reply item={item} kept={kept} actions={actions} text={{rows: kept.draft ? 3 : 1, style: {...FIELD, maxHeight: '5lh'}}} />
      </VStack>
    )
  );
}
