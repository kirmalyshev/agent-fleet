// The answer to one question as a phone takes it (#1504): a large button for each option, the
// recommended one first and filled, then a field for a note or an answer of one's own. Another
// view of what an Inbox card does: the presses and the drafts are the Inbox's (`answers.ts`).
import {useContext} from 'react';
import {Button} from '@astryxdesign/core/Button';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import {Composer, FIELD} from './Attach.tsx';
import {isUploading} from './attach.ts';
import {ExtLink} from './ExtLink.tsx';
import {currentIndex, deurl, needsNote, optParts, recommendedIndex, shortText, shortUrl, urlsIn, type Item} from './inbox.ts';
import {setCard, type Card as Kept} from './inboxStore.ts';
import {ManyRepos, NoteBox, sendFromField, Tick, type Actions} from './tabs/Inbox.tsx';

function Options({item, onChoose, isDisabled}: {item: Item; onChoose: (option: string) => void; isDisabled: boolean}) {
  const options = item.ask.options ?? [];
  const many = useContext(ManyRepos);
  const shown = (text: string) => shortText(deurl(text), many);
  const recommended = recommendedIndex(options, item.ask.recommendation);
  const at = currentIndex(options, item.answer?.answer);
  // Shown with the recommended one first; each keeps its number, so a digit key means the same.
  const order = options.map((option, i) => ({option, i})).sort((a, b) => Number(b.i === recommended) - Number(a.i === recommended));
  const links = options.flatMap((option, i) => urlsIn(option).map(url => ({url, number: i + 1})));
  return (
    <VStack gap={2}>
      {order.map(({option, i}) => {
        const {label, detail} = optParts(option);
        const marks = [i === recommended && 'recommended', i === at && 'current', needsNote(option, item.ask) && 'write a note'].filter(Boolean).join(' · ');
        return (
          <Button
            key={i}
            isDisabled={isDisabled}
            variant={i === recommended ? 'primary' : 'secondary'}
            width="100%"
            label={[shown(label), marks, detail && shown(detail)].filter(Boolean).join(', ')}
            style={{height: 'auto', minHeight: 52, paddingBlock: 'var(--spacing-2)', whiteSpace: 'normal'}}
            onClick={() => onChoose(option)}>
            <VStack gap={0} hAlign="center">
              <Text color="inherit" justify="center" wordBreak="break-word">
                <Text color="inherit" weight="semibold">{shown(label)}</Text>
                {marks && ` · ${marks}`}
              </Text>
              {detail && (
                <Text type="supporting" color="inherit" justify="center" wordBreak="break-word">
                  {shown(detail)}
                </Text>
              )}
            </VStack>
          </Button>
        );
      })}
      {links.map(({url, number}) => (
        <Text key={`${number} ${url}`} type="supporting" color="secondary" wordBreak="break-all">
          {`${shown(optParts(options[number - 1]).label)}: `}
          <ExtLink type="supporting" href={url} tooltip={url}>
            {shortUrl(url, many)}
          </ExtLink>
        </Text>
      ))}
      {item.ask.recommendation && recommended < 0 && (
        <Text type="supporting" color="secondary" wordBreak="break-word">{`Recommended: ${item.ask.recommendation}`}</Text>
      )}
    </VStack>
  );
}

function Field({item, kept, actions}: {item: Item; kept: Kept; actions: Actions}) {
  const {draft = '', isConfirming} = kept;
  const hasOptions = (item.ask.options?.length ?? 0) > 0;
  return (
    <VStack gap={2} onKeyDown={sendFromField(() => actions.send(item))}>
      <div data-keep-seen="">
        <Composer
          field={item.id}
          onSend={() => actions.send(item)}
          text={{
            'aria-label': hasOptions ? 'A note with your pick, or a free answer' : 'Reply',
            placeholder: hasOptions ? 'A note, or your own answer' : 'Your answer',
            rows: draft ? 3 : 1,
            // It grows, and a phone's keyboard leaves little room.
            style: {...FIELD, maxHeight: '5lh'},
            onChange: event => setCard(item.id, {draft: event.target.value}),
          }}
        />
      </div>
      {isConfirming ? (
        <VStack gap={2}>
          <Text type="supporting" color="secondary" wordBreak="break-word">{`Approve exactly: “${item.ask.question}”`}</Text>
          <HStack gap={2} wrap="wrap">
            <Button label="Confirm approval" variant="primary" onClick={() => actions.approve(item)} />
            <Button label="Cancel" variant="ghost" onClick={() => setCard(item.id, {isConfirming: false})} />
          </HStack>
        </VStack>
      ) : (
        <Button label="Approve as written…" variant="ghost" onClick={() => setCard(item.id, {isConfirming: true})} />
      )}
    </VStack>
  );
}

export function AnswerCard({item, kept, actions}: {item: Item; kept: Kept; actions: Actions}) {
  return (
    <VStack gap={2}>
      <Tick item={item} kept={kept} />
      {kept.note !== undefined ? (
        <NoteBox item={item} kept={kept} actions={actions} />
      ) : (
        <>
          <Options item={item} isDisabled={isUploading(kept.files)} onChoose={option => actions.choose(item, option)} />
          <Field item={item} kept={kept} actions={actions} />
        </>
      )}
    </VStack>
  );
}
