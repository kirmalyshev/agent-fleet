// What a goal's page says about its way and its leads (#2823): the steps, the questions the leads
// answer among themselves, and what they decided.
import {Failed, usePress} from './GoalActs.tsx';
import {useRef, useLayoutEffect, useState, type ReactNode} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {List, ListItem} from '@astryxdesign/core/List';
import {Text} from '@astryxdesign/core/Text';
import {Link} from '@astryxdesign/core/Link';
import {TextArea} from '@astryxdesign/core/TextArea';
import {Token} from '@astryxdesign/core/Token';
import {folded} from '../answers.ts';
import {Composer} from '../Attach.tsx';
import {composed, isUploading} from '../attach.ts';
import type {Board} from '../board.ts';
import type {GoalPage} from '../goals.ts';
import {ago, brief, day, rulesAddress, short, spelled} from '../goalsView.ts';
import type {Item} from '../inbox.ts';
import {answers, setCard, useAnswers, useKept} from '../inboxStore.ts';
import {Name} from '../Name.tsx';
import {Dim, Section, Words} from './goalParts.tsx';
import {Answered, FailedPress, OnTheWay, sendFromField, useActions, useBoardTruth} from './Inbox.tsx';

type Step = NonNullable<GoalPage['steps']>[number];
const NAMES: Record<Step['is'], string> = {proposed: 'New goal', checked: 'Checked', yes: 'Your yes', open: 'Open', close: 'Your yes to close'};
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

type Asked = {id: string; by: string; to: string; question: string};

/**
 * The person's answer to a question that waits on an agent: the press that opens the field, the
 * field, and then the Inbox's own lines of an answer on its way and sent. `head` and `beside` are
 * what stands over it and beside its press while it is open.
 */
export function InLeadsPlace({ask, board, skew, head, beside}: {ask: Asked; board: Board; skew: number; head: ReactNode; beside?: ReactNode}) {
  const {isMobile} = useAppShellMobile();
  const size = isMobile ? ('lg' as const) : ('sm' as const);
  const mine = useAnswers()[ask.id];
  const kept = useKept().cards[ask.id] ?? {};
  const actions = useActions();
  const [isOpen, setOpen] = useState(false);
  const {draft = '', files = []} = kept;
  // Words and files stay only on a card that says `beside`, and a new board may have dropped the one
  // the press made: what is typed or added here sets it in the same step (#3001), as a board drawn
  // just before is read before this effect runs. The effect is for words another tab wrote.
  const hasWords = !!draft || files.length > 0;
  useLayoutEffect(() => {
    if (isOpen && hasWords && !kept.beside) setCard(ask.id, {beside: true});
  }, [isOpen, hasWords, kept.beside, ask.id]);
  const item = board.inbox?.find(i => i.id === ask.id) ?? ({id: ask.id, ask: {by: ask.by, question: ask.question}} as Item);
  const going = folded(item, mine);
  if (going) return <OnTheWay item={item} mine={mine} skew={skew} answer={going} heading={ask.question} />;
  if (item.answer && !kept.isChanging && mine?.phase !== 'failed') {
    return <Answered item={item} mine={mine} heading={ask.question} onChange={() => (setCard(ask.id, {isChanging: true}), setOpen(true))} />;
  }
  const send = () => {
    if (composed(draft, files) && !isUploading(files)) actions.send(item);
  };
  return (
    // Not `data-card`: no key of the Inbox's cards is for this one. It only says whose field is in it.
    <Card padding={4} data-answering={ask.id}>
      <VStack gap={2}>
        {head}
        {mine?.phase === 'failed' && <FailedPress item={item} mine={mine} actions={actions} />}
        {isOpen ? (
          <VStack gap={2} onKeyDown={sendFromField(send)}>
            <Text type="supporting" color="secondary" display="block" aria-hidden="true">Your answer</Text>
            <Composer field={ask.id} isBeside hasNoSend onSend={send} text={{'aria-label': 'Your answer', rows: 2, onChange: event => setCard(ask.id, {beside: true, draft: event.target.value})}} />
            <Dim>{`Goes to ${short(ask.by)}, who asked. ${short(ask.to)} is told, so the question is closed for it.`}</Dim>
            <HStack gap={2} wrap="wrap">
              <Button size={size} variant="primary" label="Send" isDisabled={!composed(draft, files) || isUploading(files)} onClick={send} />
              <Button size={size} variant="secondary" label="Cancel" onClick={() => (setOpen(false), setCard(ask.id, {isChanging: false}))} />
            </HStack>
          </VStack>
        ) : (
          <HStack gap={2} wrap="wrap">
            <Button size={size} variant="secondary" label="Answer it yourself" onClick={() => (setCard(ask.id, {beside: true}), setOpen(true))} />
            {beside}
          </HStack>
        )}
      </VStack>
    </Card>
  );
}

/** One question between two agents. */
function Question({ask, board, skew}: {ask: Between; board: Board; skew: number}) {
  const now = Date.now() + skew;
  const {reminder} = ask;
  const late = reminder && (reminder.read ? `Reminder read ${spelled(reminder.read, now)} ago` : 'Reminder delivered, not read');
  return (
    <InLeadsPlace
      ask={ask}
      board={board}
      skew={skew}
      head={
        <>
          <Words><Text weight="semibold">{ask.question}</Text></Words>
          <HStack gap={1} vAlign="center" wrap="wrap">
            <Name>{short(ask.by)}</Name>
            {ask.escalated ? (
              <Text type="supporting" color="secondary">{`asks, ${spelled(ask.since, now)}`}</Text>
            ) : (
              <>
                <Text type="supporting" color="secondary">asks</Text>
                {/* No space before the comma. */}
                <HStack vAlign="center">
                  <Name>{short(ask.to)}</Name>
                  <Text type="supporting" color="secondary">{`, ${spelled(ask.since, now)}`}</Text>
                </HStack>
              </>
            )}
          </HStack>
          {ask.escalated && <HStack><Token size="sm" color="yellow" label="Now with the coordinator" /></HStack>}
          {ask.silent && <Dim>{`${short(ask.to)} did not answer in time.`}</Dim>}
          {late && <Dim>{late}</Dim>}
        </>
      }
    />
  );
}

export function BetweenLeads({between, board, skew, askedAt}: {between: GoalPage['between']; board: Board; skew: number; askedAt: number}) {
  useBoardTruth(board, askedAt);
  // One answered during this visit stays, with its Undo, though the hub drops it from the goal.
  const listed = useRef(new Map<string, Between>());
  for (const ask of between ?? []) listed.current.set(ask.id, ask);
  // A late Undo stays in the store for good: alone it keeps no question, which would be drawn open
  // once the hub lists its card no longer (#3114).
  const answers_ = answers.get();
  const shown = [...listed.current.values()].filter(a => between?.some(b => b.id === a.id) || (answers_[a.id] && answers_[a.id].phase !== 'late') || board.inbox?.some(i => i.id === a.id));
  if (!shown.length) return null;
  return (
    <Section title={`Questions between the leads ${between?.length ?? 0}`}>
      <Dim>The leads settle these. You can step in.</Dim>
      {shown.map(ask => <Question key={ask.id} ask={ask} board={board} skew={skew} />)}
    </Section>
  );
}

/**
 * "This was mine to decide" opens the field for what it should be. Each of its two presses says
 * so to the lead; the field goes with the next reading of the page.
 */
function Claim({ask, token}: {ask: string; token: string}) {
  const {isMobile} = useAppShellMobile();
  const size = isMobile ? ('lg' as const) : ('sm' as const);
  const press = usePress(token);
  const [isOpen, setOpen] = useState(false);
  const [words, setWords] = useState('');
  if (!isOpen) return <Button size={size} variant="secondary" label="This was mine to decide" onClick={() => setOpen(true)} />;
  const send = (said?: string) => void press.send({do: 'claim', ask, ...(said && {words: said})});
  return (
    <VStack gap={1.5} width="100%" onKeyDown={e => e.key === 'Escape' && !words && setOpen(false)}>
      <TextArea label="What should it be?" value={words} onChange={setWords} rows={2} maxLength={500} hasAutoFocus />
      <HStack gap={2} wrap="wrap">
        <Button size={size} variant="primary" label="Send" isDisabled={press.isOff || !words.trim()} onClick={() => send(words.trim())} />
        <Button size={size} variant="secondary" label="Leave it, but ask me next time" isDisabled={press.isOff} onClick={() => send()} />
      </HStack>
      <Failed press={press} typed={words.trim()} resend={body => void press.send(body)} />
    </VStack>
  );
}

type Decided = NonNullable<GoalPage['decided']>[number];

/** A time in a sentence: "just now" in place of "0m ago". */
const when = (at: string, now: number) => (brief(at, now) === '0m' ? 'just now' : ago(at, now));

/** Who decided, when, and by which of a lead's rows, each rule a link to the project's Rules. */
function DecidedBy({d, project, now}: {d: Decided; project: string; now: number}) {
  const by = `${short(d.by)}, ${when(d.at, now)}`;
  if (!d.rule) return <Dim>{`${by}.${d.why ? ` ${d.why}` : ''}`}</Dim>;
  return (
    <Dim>
      {`${by}, by the rule “`}
      <Link href={rulesAddress(project)} type="supporting" hasUnderline>{d.rule}</Link>
      {`”${d.why ? `: ${d.why}` : '.'}`}
    </Dim>
  );
}

/** What the person said of a decision, and who heard it. */
function Claimed({d, project, now}: {d: Decided; project: string; now: number}) {
  if (!d.claimedAt) return null;
  const names = (d.told ?? []).map(a => (a === 'coordinator' ? 'the coordinator' : short(a)));
  const at = when(d.claimedAt, now);
  // Under the person's own words the time of it goes unsaid while it is now.
  const since = at !== 'just now' ? `, ${at}` : d.claimedWords ? '' : ` ${at}`;
  const told = names.length ? `Told ${names.join(' and ')}${since}.` : undefined;
  return (
    <Dim>
      <span aria-hidden="true" style={{color: 'var(--color-success)'}}>● </span>
      {!told
        ? `You said this was yours, ${at}. Passed on.`
        : d.claimedWords
          ? `${told} The old decision holds until the lead changes it.`
          : `You left it as it is. ${told} Next time it comes to you.`}{' '}
      <Link href={rulesAddress(project)} type="supporting" hasUnderline>Change the rule</Link>
    </Dim>
  );
}

export function DecidedByLeads({decided, project, writes, token, now}: {decided: GoalPage['decided']; project: string; writes?: boolean; token: string; now: number}) {
  if (!decided?.length) return null;
  const rows: ReactNode = decided.map(d => (
    <ListItem
      key={d.id}
      align="first-line"
      label={<Words>{d.words}</Words>}
      description={
        <VStack gap={1.5} hAlign="start">
          <DecidedBy d={d} project={project} now={now} />
          {writes && d.claimable && <Claim ask={d.id} token={token} />}
          <Claimed d={d} project={project} now={now} />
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
