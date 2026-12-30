// What the Inbox shows of goals (#2166): the ones that wait for the person, the new ones a lead
// wrote, and the goal a text sent with Start new came to. The hub says which (`goals.ts`).
import {useState} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {Icon} from '@astryxdesign/core/Icon';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {List, ListItem} from '@astryxdesign/core/List';
import {Selector} from '@astryxdesign/core/Selector';
import {Heading, Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import {Banner} from '@astryxdesign/core/Banner';
import {ChevronRight, Target} from 'lucide-react';
import type {GivenGoal, GoalsBoard, InboxWait} from '../goals.ts';
import {ago, brief, goalAddress, plural, short, spelled} from '../goalsView.ts';
import {Accept, Failed, Foot, Reword, usePress, Window, type Wording} from './GoalActs.tsx';
import type {Board} from '../board.ts';
import {usePanes} from '../OpenPane.tsx';
import {InLeadsPlace} from './GoalLeads.tsx';
import {sayNotAGoal} from '../goalNo.ts';
import {NotAGoalLine, useNotAGoal} from './NotAGoal.tsx';
import {Dim, Shape, Words} from './goalParts.tsx';

const Bold = ({children}: {children: string}) => <span style={{color: 'var(--color-text-orange)', fontWeight: 600}}>{children}</span>;

/** The second line of a goal that waits: why it does. */
function Why({wait, now}: {wait: InboxWait; now: number}) {
  if (wait.kind !== 'wait') {
    const [asks, says] = wait.kind === 'close' ? ['Is it reached?', 'says yes'] : ['Change it?', 'asks for new words'];
    return <Dim><Bold>{asks}</Bold>{` ${short(wait.by)} ${says}`}</Dim>;
  }
  return <Dim><Bold>{wait.pr ? `PR #${wait.pr.number} waits for you:` : 'Waits for you:'}</Bold>{` ${wait.what}, for ${brief(wait.since, now)}`}</Dim>;
}

const Title = ({children}: {children: string}) => <Heading level={5} accessibilityLevel={2} color="secondary">{children}</Heading>;

function Fresh({goal, token, now}: {goal: GoalsBoard['fresh'][number]; token: string; now: number}) {
  const {isMobile} = useAppShellMobile();
  const [isReword, setReword] = useState(false);
  const wording: Wording = {id: goal.id, phase: 'open', lead: {agent: goal.by}, words: {version: goal.version, text: goal.text, known: goal.known}};
  const presses = (
    <HStack gap={2} vAlign="center" wrap="wrap">
      <Accept key={goal.version} goal={wording} token={token} isQuiet />
      <Button size={isMobile ? 'md' : 'sm'} variant="secondary" label="Reword" onClick={() => setReword(true)} />
    </HStack>
  );
  return (
    <ListItem
      align="first-line"
      label={<Words><Link href={goalAddress(goal.id)} color="primary">{goal.text}</Link></Words>}
      description={
        <VStack gap={0.5}>
          {goal.known && <Dim>{`Reached when: ${goal.known}`}</Dim>}
          <Dim>{`${short(goal.by)}, ${ago(goal.at, now)} · ${goal.project}`}</Dim>
          {isMobile && presses}
          {isReword && <Reword goal={wording} token={token} onClose={() => setReword(false)} />}
        </VStack>
      }
      endContent={isMobile ? undefined : presses}
    />
  );
}

const theName = (name: string) => (name === 'coordinator' ? 'the coordinator' : name);

/** A goal that waits for the person's yes, as a card among the questions. */
function NewGoal({goal, goals, token, now}: {goal: GoalsBoard['fresh'][number]; goals: GoalsBoard; token: string; now: number}) {
  const {isMobile} = useAppShellMobile();
  const [isReword, setReword] = useState(false);
  const not = useNotAGoal(goal.id, goals.rows.find(r => r.id === goal.id));
  const wording: Wording = {id: goal.id, phase: 'proposed', words: {version: goal.version, text: goal.text, known: goal.known}};
  const by = short(goal.by);
  const size = isMobile ? ('md' as const) : ('sm' as const);
  if (not.away) return <Card padding={4}><NotAGoalLine id={goal.id} {...not} skew={now - Date.now()} /></Card>;
  return (
    <Card padding={5}>
      <VStack gap={3}>
        <HStack gap={2} vAlign="start" hAlign="between" wrap="wrap">
          <Heading level={2} wordBreak="break-word"><Link href={goalAddress(goal.id)} type="inherit" weight="semibold" color="primary">{goal.text}</Link></Heading>
          <Token size="sm" color="orange" label="New goal" />
        </HStack>
        {goal.known && <Words><b>Reached when: </b>{goal.known}</Words>}
        <Dim>{`Written by ${theName(by)}.${goal.checked ? ` Checked by ${theName(short(goal.checked.by))}${goal.checked.words ? `: ${goal.checked.words}` : '.'}` : ''}`}</Dim>
        <HStack gap={2} vAlign="center" wrap="wrap">
          <Accept key={goal.version} goal={wording} token={token} label="Yes, start" />
          <Button size={size} variant="secondary" label="Reword" onClick={() => setReword(true)} />
          <Button size={size} variant="secondary" label="Not a goal" onClick={() => sayNotAGoal(goal.id, goal.text)} />
        </HStack>
        {not.mine?.phase === 'failed' && <Banner status="error" title={`Not saved: ${not.mine.error}`} endContent={<Button size={size} variant="primary" label="Try again" onClick={() => sayNotAGoal(goal.id, goal.text)} />} />}
        {isReword && <Reword goal={wording} token={token} onClose={() => setReword(false)} />}
      </VStack>
    </Card>
  );
}

/** A question the coordinator was reminded of and has not answered. */
function Unanswered({ask, board, token, now}: {ask: NonNullable<GoalsBoard['unanswered']>[number]; board: Board; token: string; now: number}) {
  const {isMobile} = useAppShellMobile();
  const paneOf = usePanes(token, true);
  const pane = paneOf(ask.to);
  return (
    <InLeadsPlace
      ask={ask}
      board={board}
      skew={now - Date.now()}
      head={
        <>
          <HStack gap={2} vAlign="start" hAlign="between" wrap="wrap">
            <Heading level={2}>The coordinator does not answer</Heading>
            <Token size="sm" color="yellow" label={`No answer for ${spelled(ask.since, now)}`} />
          </HStack>
          <Words><Text type="code">{short(ask.by)}</Text>{` asks it: “${ask.question}”`}</Words>
        </>
      }
      beside={pane && <Button size={isMobile ? 'lg' : 'sm'} variant="secondary" label="Open the coordinator’s pane" href={pane} />}
    />
  );
}

export function NewGoals({goals, board, token, now}: {goals: GoalsBoard; board: Board; token: string; now: number}) {
  return (
    <>
      {goals.proposed?.map(goal => <NewGoal key={goal.id} goal={goal} goals={goals} token={token} now={now} />)}
      {/* On a phone each is a line of the list, which opens to this. */}
      {goals.unanswered?.map(ask => <Unanswered key={ask.id} ask={ask} board={board} token={token} now={now} />)}
    </>
  );
}

export function GoalsInbox({goals, token, now}: {goals: GoalsBoard; token: string; now: number}) {
  // One line for all of them where the hub sends no cards for them.
  const proposed = goals.proposed ? 0 : (goals.counts.proposed ?? 0);
  return (
    <>
      {goals.waiting.length > 0 && (
        <VStack gap={2}>
          <Title>{`Goals that wait for you ${goals.waiting.length}`}</Title>
          <Card padding={0}>
            <List hasDividers density="balanced">
              {goals.waiting.map((wait, at) => (
                <ListItem
                  key={`${wait.goal.id} ${at}`}
                  align="first-line"
                  href={goalAddress(wait.goal.id)}
                  startContent={<Shape state="asking" label="waits for you" />}
                  label={<Words>{wait.goal.text}</Words>}
                  description={<Why wait={wait} now={now} />}
                  endContent={<Icon icon={ChevronRight} />}
                />
              ))}
            </List>
          </Card>
        </VStack>
      )}
      {goals.fresh.length > 0 && (
        <VStack gap={2}>
          <Title>{`New goals, written by a lead ${goals.fresh.length}`}</Title>
          <Card padding={0}>
            <List hasDividers density="balanced">
              {goals.fresh.map(goal => <Fresh key={goal.id} goal={goal} token={token} now={now} />)}
            </List>
          </Card>
        </VStack>
      )}
      {proposed > 0 && (
        <Card padding={0}>
          <List density="balanced">
            <ListItem href="#goals" label={proposed === 1 ? '1 proposed goal waits for your yes' : `${proposed} proposed goals wait for your yes`} endContent={<Icon icon={ChevronRight} />} />
          </List>
        </Card>
      )}
      {goals.noted.length > 0 && (
        <Dim>
          {`Your leads noted ${plural(goals.noted.length, 'new thing')} you said. `}
          <Link href="#goals/notes" type="supporting" hasUnderline>{`Check ${goals.noted.length === 1 ? 'it' : 'them'} in Goals`}</Link>
        </Dim>
      )}
      {goals.decisionsFailed && <Dim>{goals.decisionsFailed}</Dim>}
    </>
  );
}

/** Where a sent text belongs: under a goal that is there, a new one of its own, or none. */
function MoveGiven({given, at, goals, token, onClose}: {given: {id: string; text: string}; at: GivenGoal; goals: GoalsBoard; token: string; onClose: () => void}) {
  const options = [
    ...goals.rows.filter(r => r.id !== at.id).map(r => ({value: r.id, label: `${r.project}: ${r.text}`})),
    // A new goal in the project it is new in already would be the same again.
    ...goals.projects.filter(p => !at.isNew || p.name !== at.project).map(p => ({value: `new ${p.name}`, label: `New goal in ${p.name}`})),
    {value: 'none', label: 'No goal'},
  ];
  const [to, setTo] = useState<string>();
  const press = usePress(token);
  return (
    <Window title="Move" onClose={onClose} foot={<><Failed press={press} again={false} /><Foot onClose={onClose} press={press} label="Move" isOff={!to} onPress={() => void press.send({do: 'given', given: given.id, to: to! === 'none' ? 'none' : to!.startsWith('new ') ? {new: to!.slice(4)} : {goal: to!}}, onClose)} /></>}>
      <Words>{given.text}</Words>
      <Selector label="Where it belongs" placeholder="Choose" value={to} onChange={setTo} options={options} />
    </Window>
  );
}

/** Under a sent text: the goal it came to. */
export function GivenGoalLine({given, goal, goals, token}: {given: {id: string; text: string}; goal: GivenGoal; goals: GoalsBoard; token: string}) {
  const {isMobile} = useAppShellMobile();
  const [open, setOpen] = useState<'reword' | 'move' | null>(null);
  const wording: Wording = {id: goal.id, phase: 'open', words: {version: goal.version, text: goal.text, known: goal.known}};
  const size = isMobile ? ('md' as const) : ('sm' as const);
  return (
    <HStack gap={2} vAlign="center" wrap="wrap" style={{paddingInlineStart: 'var(--spacing-4)'}}>
      <Icon icon={Target} size="sm" color="secondary" />
      <StackItem size="fill" style={{minWidth: 0, flexBasis: isMobile ? '80%' : 0}}>
        <Text display="block" wordBreak="break-word">
          <b>{goal.isNew ? `New goal in ${goal.project}: ` : 'Part of: '}</b>
          <Link href={goalAddress(goal.id)} color="primary">{goal.text}</Link>
        </Text>
      </StackItem>
      {goal.isNew && <Button size={size} variant="secondary" label="Reword" onClick={() => setOpen('reword')} />}
      <Button size={size} variant="secondary" label="Move" onClick={() => setOpen('move')} />
      {open === 'reword' && <Reword goal={wording} token={token} onClose={() => setOpen(null)} />}
      {open === 'move' && <MoveGiven given={given} at={goal} goals={goals} token={token} onClose={() => setOpen(null)} />}
    </HStack>
  );
}
