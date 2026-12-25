// The answer to one question as a phone takes it (#1504): a field for a note or an answer of
// one's own, with a button for each option beside its Send or above it (#1879). Another view of
// what an Inbox card does: the presses and the drafts are the Inbox's (`answers.ts`).
import {VStack} from '@astryxdesign/core/Layout';
import {Composer, FIELD} from './Attach.tsx';
import {isUploading} from './attach.ts';
import {type Item} from './inbox.ts';
import {setCard, type Card as Kept} from './inboxStore.ts';
import {hasDetail, NoteBox, OptionNotes, optionButtons, sendFromField, Tick, type Actions} from './tabs/Inbox.tsx';

function Field({item, kept, actions}: {item: Item; kept: Kept; actions: Actions}) {
  const {draft = ''} = kept;
  const hasOptions = (item.ask.options?.length ?? 0) > 0;
  return (
    <VStack gap={2} onKeyDown={sendFromField(() => actions.send(item))}>
      <OptionNotes item={item} isFinger />
      <Composer
        field={item.id}
        isKeptSeen
        onSend={() => actions.send(item)}
        choices={optionButtons({item, current: item.answer?.answer, isFinger: true, isDisabled: isUploading(kept.files), onChoose: option => actions.choose(item, option)})}
        isChoicesAbove={hasDetail(item)}
        text={{
          'aria-label': hasOptions ? 'A note with your pick, or a free answer' : 'Reply',
          placeholder: hasOptions ? 'A note, or your own answer' : 'Your answer',
          rows: draft ? 3 : 1,
          // It grows, and a phone's keyboard leaves little room.
          style: {...FIELD, maxHeight: '5lh'},
          onChange: event => setCard(item.id, {draft: event.target.value}),
        }}
      />
      <Tick item={item} kept={kept} />
    </VStack>
  );
}

export function AnswerCard({item, kept, actions}: {item: Item; kept: Kept; actions: Actions}) {
  return (
    kept.note !== undefined ? (
      <NoteBox item={item} kept={kept} actions={actions} />
    ) : (
      <Field item={item} kept={kept} actions={actions} />
    )
  );
}
