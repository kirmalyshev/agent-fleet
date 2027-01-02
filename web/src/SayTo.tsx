// The field that writes about a task, under a report (#3251) or to a goal's lead (#2918): whom the
// words go to, said before they are sent, and whether they arrived. Any page can have one: it needs
// only what it is about.
import {useRef, useState} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Banner} from '@astryxdesign/core/Banner';
import {Button} from '@astryxdesign/core/Button';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import {pressId} from './answers.ts';
import {Composer, SentFiles} from './Attach.tsx';
import {composed, isUploading, plain} from './attach.ts';
import {ago} from './goalsView.ts';
import {cardOf, setCard, useKept, wordsArrived, wordsPlace} from './inboxStore.ts';
import {ARRIVED, goesTo, heard, postSay, said, talkPath, thread, type About, type Saying, type SaidBefore, type Talk, wentTo} from './say.ts';
import {sendFromField} from './tabs/Inbox.tsx';
import {askSoon, useAsked} from './useAsked.ts';

/** How often an open field asks whether its words arrived. */
const TALK_MS = 5_000;

export const useTalk = (about: About, token: string, isWanted = true) => useAsked<Talk>(talkPath(about), token, TALK_MS, isWanted);

const Small = ({children}: {children: string}) => <Text type="supporting" color="secondary" display="block" wordBreak="break-word">{children}</Text>;

/** What was written here before, the newest last, each with how far it got. */
function Before({of, now}: {of: SaidBefore[]; now: number}) {
  return of.map(m => (
    <VStack key={m.id} gap={0.5} data-said={m.state}>
      <SentFiles text={m.text} />
      <Text display="block" wordBreak="break-word" style={{whiteSpace: 'pre-wrap'}}>{plain(m.text)}</Text>
      <Small>{youTo(m, now)}</Small>
    </VStack>
  ));
}

const youTo = (m: SaidBefore, now: number) => [`You to ${m.to.split('/').pop()}, ${ago(m.since, now)}`, m.state && ARRIVED[m.state]].filter(Boolean).join(' · ');

const Words = ({text}: {text: string}) => <Text display="block" wordBreak="break-word" style={{whiteSpace: 'pre-wrap'}}>{text}</Text>;

/** A goal's talk: the lead's words at the start, the person's at the end. */
function Thread({of, now}: {of: Talk; now: number}) {
  return (
    <VStack gap={3}>
      {of.older && <Small>Older words are not shown here.</Small>}
      {of.missing && <Small>{`The lead’s answers may be missing here: ${of.missing}.`}</Small>}
      {thread(of).map(m =>
        'lead' in m ? (
          <VStack key={m.lead.id} gap={0.5} data-lead-said="" style={{maxWidth: '75ch'}}>
            <Small>{`${m.lead.by.split('/').pop()} · ${ago(m.lead.at, now)}`}</Small>
            <Words text={m.lead.text} />
          </VStack>
        ) : (
          <VStack key={m.you.id} gap={0.5} data-said={m.you.state ?? 'old'} style={{alignSelf: 'flex-end', maxWidth: 'min(75ch, 90%)', padding: 'var(--spacing-2) var(--spacing-3)', background: 'var(--color-background-muted)'}}>
            <SentFiles text={m.you.text} />
            <Words text={plain(m.you.text)} />
            <Small>{youTo(m.you, now)}</Small>
          </VStack>
        ),
      )}
    </VStack>
  );
}

export function SayTo({about, token, skew, label, isOpenedHere}: {about: About; token: string; skew: number; /** The field's name. */ label: string; /** A press just opened it: the focus goes in. */ isOpenedHere?: boolean}) {
  const {isMobile} = useAppShellMobile();
  const talk = useTalk(about, token);
  const place = wordsPlace('say', ...Object.entries(about).flat());
  const {draft = '', files = []} = useKept().cards[place] ?? {};
  const [state, setState] = useState<Saying>({at: 'idle'});
  // Read by a second click before the page is drawn again.
  const held = useRef(state);
  const put = (next: Saying) => void setState((held.current = next));
  const text = composed(draft, files);
  const canSend = !!text && !isUploading(files) && !!talk?.to && state.at !== 'sending';
  const send = async () => {
    if (!canSend) return;
    const sending = said(held.current, text, talk!.to!.agent, pressId);
    if (!sending) return;
    const sent = cardOf(place);
    put(sending);
    const reply = await postSay(token, {...about, press: sending.press, text});
    put(heard(held.current, sending.press, reply));
    if (reply.ok) wordsArrived(place, sent);
    askSoon(talkPath(about), token);
  };
  return (
    <VStack gap={2} data-say="" data-keep-seen="" onKeyDown={sendFromField(() => void send())}>
      {talk && ('goal' in about ? <Thread of={talk} now={Date.now() + skew} /> : <Before of={talk.said} now={Date.now() + skew} />)}
      <Composer
        field={place}
        hasNoSend
        onSend={() => void send()}
        text={{'aria-label': label, placeholder: label, rows: 2, autoFocus: isOpenedHere, readOnly: state.at === 'sending', onChange: event => setCard(place, {draft: event.target.value, at: Date.now()})}}
      />
      {state.at === 'failed' && state.text === text && <Banner status="error" title={`Not sent: ${state.error}`} description="Your text is kept. Send tries again." />}
      <HStack gap={3} vAlign="center" wrap="wrap">
        <Button label="Send" variant="primary" size={isMobile ? 'lg' : 'md'} isDisabled={!canSend} isLoading={state.at === 'sending'} onClick={() => void send()} />
        <div role="status" style={{flex: '1 1 200px', minWidth: 0}}>
          <Small>{state.at === 'sent' && !text ? wentTo(state.to, state.shown) : talk ? goesTo(talk.to, about) : 'Asking the hub who gets it…'}</Small>
        </div>
      </HStack>
    </VStack>
  );
}
