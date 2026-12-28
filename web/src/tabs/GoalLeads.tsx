// What a goal's page says about its way and its leads (#2823): the steps, the questions the leads
// answer among themselves, and what they decided.
import {useRef, useState, type ReactNode} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {List, ListItem} from '@astryxdesign/core/List';
import {Text} from '@astryxdesign/core/Text';
import {folded} from '../answers.ts';
import {Composer} from '../Attach.tsx';
import {composed, isUploading} from '../attach.ts';
import type {Board} from '../board.ts';
import type {GoalPage} from '../goals.ts';
import {ago, day, short, spelled} from '../goalsView.ts';
import type {Item} from '../inbox.ts';
import {answers, setCard, useAnswers, useKept} from '../inboxStore.ts';
import {Name} from '../Name.tsx';
import {Dim, Section, Words} from './goalParts.tsx';
import {Answered, FailedPress, OnTheWay, sendFromField, useActions, useBoardTruth} from './Inbox.tsx';

type Step = NonNullable<GoalPage['steps']>[number];
const NAMES: Record<Step['is'], string> = {proposed: 'Proposed', checked: 'Checked', yes: 'Your yes', open: 'Open', close: 'Your yes to close'};
const HUES: Record<Step['mark'], string> = {done: 'var(--color-success)', now: 'var(--color-text-primary)', later: 'var(--color-border)'};

/** What stands under a step's name. */
function under({mark, by, at}: Step) {
  if (mark === 'now') return 'now';
  if (mark === 'later') return 'not yet';
  return [by === undefined ? undefined : by === 'you' ? 'you' : short(by), at && day(at)].filter(Boolean).join(', ');
}

/** Where the goal is on its way: beside each other, and on a phone under each other. */
export function Steps({steps}: {steps: GoalPage['steps']}) {
  const {isMobile} = useAppShellMobile();
  if (!steps?.length) return null;
  if (isMobile) {
    return (
      <Card padding={0}>
        <List hasDividers density="balanced">
          {steps.map(s => (
            <ListItem
              key={s.is}
              startContent={<span aria-hidden="true" style={{width: 12, height: 12, flex: 'none', borderRadius: 'var(--radius-full)', boxSizing: 'border-box', border: `2px solid ${HUES[s.mark]}`, background: s.mark === 'later' ? 'transparent' : HUES[s.mark]}} />}
              label={
                <HStack gap={2} vAlign="center" wrap="wrap">
                  <Text weight="semibold">{NAMES[s.is]}</Text>
                  {s.mark !== 'later' && <Text type="supporting" color="secondary">{under(s)}</Text>}
                </HStack>
              }
            />
          ))}
        </List>
      </Card>
    );
  }
  return (
    <ol aria-label="The goal's way" style={{display: 'grid', gridTemplateColumns: `repeat(${steps.length}, minmax(0, 1fr))`, gap: 'var(--spacing-2)', margin: 0, padding: 0, listStyle: 'none'}}>
      {steps.map(s => (
        <li key={s.is} style={{borderTop: `4px solid ${HUES[s.mark]}`, paddingTop: 'var(--spacing-2)'}}>
          <Text weight="semibold" display="block">{NAMES[s.is]}</Text>
          <Text type="supporting" color="secondary" display="block">{under(s)}</Text>
        </li>
      ))}
    </ol>
  );
}

type Between = NonNullable<GoalPage['between']>[number];

/** One question between two agents, which the person can answer in the leads' place. */
function Question({ask, board, skew}: {ask: Between; board: Board; skew: number}) {
  const {isMobile} = useAppShellMobile();
  const size = isMobile ? ('lg' as const) : ('sm' as const);
  const mine = useAnswers()[ask.id];
  const kept = useKept().cards[ask.id] ?? {};
  const actions = useActions();
  const [isOpen, setOpen] = useState(false);
  const {draft = '', files = []} = kept;
  // What the hub and the press say of it once it is answered: the Inbox's own lines.
  const item = board.inbox?.find(i => i.id === ask.id) ?? ({id: ask.id, ask: {}} as Item);
  const going = folded(item, mine);
  if (going) return <OnTheWay item={item} mine={mine} skew={skew} answer={going} heading={ask.question} />;
  if (item.answer && !kept.isChanging && mine?.phase !== 'failed') {
    return <Answered item={item} mine={mine} heading={ask.question} onChange={() => (setCard(ask.id, {isChanging: true}), setOpen(true))} />;
  }
  const send = () => {
    if (draft && !isUploading(files)) actions.send(item);
  };
  return (
    <Card padding={4}>
      <VStack gap={2}>
        <Words><Text weight="semibold">{ask.question}</Text></Words>
        <HStack gap={1} vAlign="center" wrap="wrap">
          <Name>{short(ask.by)}</Name>
          <Text type="supporting" color="secondary">asks</Text>
          <Name>{short(ask.to)}</Name>
          <Text type="supporting" color="secondary">{`, ${spelled(ask.since, Date.now() + skew)}`}</Text>
        </HStack>
        {mine?.phase === 'failed' && <FailedPress item={item} mine={mine} actions={actions} />}
        {isOpen ? (
          <VStack gap={2} onKeyDown={sendFromField(send)}>
            <Text type="supporting" color="secondary" display="block" aria-hidden="true">Your answer</Text>
            <Composer field={ask.id} hasNoSend onSend={send} text={{'aria-label': 'Your answer', rows: 2, onChange: event => setCard(ask.id, {draft: event.target.value})}} />
            <Dim>{`Goes to ${short(ask.by)}, who asked. ${short(ask.to)} is told, so the question is closed for it.`}</Dim>
            <HStack gap={2} wrap="wrap">
              <Button size={size} variant="primary" label="Send" isDisabled={!composed(draft, files) || isUploading(files)} onClick={send} />
              <Button size={size} variant="secondary" label="Cancel" onClick={() => setOpen(false)} />
            </HStack>
          </VStack>
        ) : (
          <HStack>
            <Button size={size} variant="secondary" label="Answer it yourself" onClick={() => setOpen(true)} />
          </HStack>
        )}
      </VStack>
    </Card>
  );
}

export function BetweenLeads({between, board, skew, askedAt}: {between: GoalPage['between']; board: Board; skew: number; askedAt: number}) {
  useBoardTruth(board, askedAt);
  // One answered during this visit stays, with its Undo, though the hub drops it from the goal.
  const listed = useRef(new Map<string, Between>());
  for (const ask of between ?? []) listed.current.set(ask.id, ask);
  const answers_ = answers.get();
  const shown = [...listed.current.values()].filter(a => between?.some(b => b.id === a.id) || answers_[a.id] || board.inbox?.some(i => i.id === a.id));
  if (!shown.length) return null;
  return (
    <Section title={`Questions between the leads ${between?.length ?? 0}`}>
      <Dim>The leads settle these. You can step in.</Dim>
      {shown.map(ask => <Question key={ask.id} ask={ask} board={board} skew={skew} />)}
    </Section>
  );
}

export function DecidedByLeads({decided, writes, now}: {decided: GoalPage['decided']; writes?: boolean; now: number}) {
  const {isMobile} = useAppShellMobile();
  if (!decided?.length) return null;
  const rows: ReactNode = decided.map(d => (
    <ListItem
      key={d.id}
      align="first-line"
      label={<Words>{d.words}</Words>}
      description={
        <VStack gap={1.5} hAlign="start">
          <Dim>{`${short(d.by)}, ${ago(d.at, now)}.${d.why ? ` ${d.why}` : ''}`}</Dim>
          {/* TODO(second pull request): the press that writes it. */}
          {writes && <Button size={isMobile ? 'lg' : 'sm'} variant="secondary" label="This was mine to decide" />}
        </VStack>
      }
    />
  ));
  return (
    <Section title={`Decided by the leads ${decided.length}`}>
      <Card padding={0}>
        <List hasDividers density="balanced">{rows}</List>
      </Card>
    </Section>
  );
}
