// What stands under a report of the coordinator's (#3251): the card it speaks of, with its answer
// where it has one, and the way to go on from it.
import {useState} from 'react';
import {Button} from '@astryxdesign/core/Button';
import {VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {Text} from '@astryxdesign/core/Text';
import {plain} from './attach.ts';
import type {ReportCard} from './board.ts';
import {ago} from './goalsView.ts';
import {shortText} from './inbox.ts';
import {SayTo} from './SayTo.tsx';
import {FLUSH} from './TaskRow.tsx';

/** The card, as a link while it waits; with the answer once it has one. */
function CardOf({card, now}: {card: ReportCard; now: number}) {
  const question = shortText(card.question);
  return (
    <VStack gap={0.5} data-report-card={card.id}>
      <Text type="supporting" display="block" wordBreak="break-word">
        {card.open ? (
          <>{'Its card waits for you: '}<Link type="supporting" href={`#inbox/${encodeURIComponent(card.id)}`} hasUnderline>{question}</Link></>
        ) : (
          `Its card: ${question}`
        )}
      </Text>
      {!card.open && (
        <Text type="supporting" color="secondary" display="block" wordBreak="break-word">
          {card.answer === undefined ? 'It was taken back without an answer.' : `You answered${card.at ? ` ${ago(card.at, now)}` : ''}: “${plain(card.answer)}”`}
        </Text>
      )}
    </VStack>
  );
}

export function ReportEnd({given, card, says, token, skew}: {given: string; card?: ReportCard; /** The hub takes a reply. */ says?: boolean; token: string; skew: number}) {
  const [isOpen, setOpen] = useState(false);
  if (!card && !says) return null;
  return (
    <VStack gap={2}>
      {card && <CardOf card={card} now={Date.now() + skew} />}
      {says && (isOpen ? (
        <SayTo about={{given}} token={token} skew={skew} label="Reply to this report" isOpenedHere />
      ) : (
        <div><Button label="Reply" aria-expanded={false} size="sm" variant="ghost" style={FLUSH} onClick={() => setOpen(true)} /></div>
      ))}
    </VStack>
  );
}
