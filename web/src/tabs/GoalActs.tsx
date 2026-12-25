// What a person does to a goal (#2166): the presses, their windows, and the two cards a lead's
// proposal shows. A press is `goalsPress.ts`; the hub decides what it does.
import {useRef, useState, type ReactNode} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Banner} from '@astryxdesign/core/Banner';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {Dialog} from '@astryxdesign/core/Dialog';
import {DropdownMenu} from '@astryxdesign/core/DropdownMenu';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {List, ListItem} from '@astryxdesign/core/List';
import {Heading, Text} from '@astryxdesign/core/Text';
import {TextArea} from '@astryxdesign/core/TextArea';
import {pressId} from '../answers.ts';
import {ExtLink} from '../ExtLink.tsx';
import {MAX_CHARS, type Compare, type GoalName, type GoalPage, type GoalPress, type GoalsBoard, type Run} from '../goals.ts';
import {answered, postPress, pressed, type PressBody, type Pressing} from '../goalsPress.ts';
import {ago, dayTime, plural, short} from '../goalsView.ts';
import {Dim, Shape, TALL, Words} from './goalParts.tsx';

export function usePress(token: string) {
  const [state, setState] = useState<Pressing>({at: 'idle'});
  // Read by a second click before the page is drawn again.
  const held = useRef(state);
  const put = (next: Pressing) => {
    held.current = next;
    setState(next);
  };
  const send = async (body: PressBody, onDone?: (said?: 'coordinator') => void) => {
    const sending = pressed(held.current, body, pressId);
    if (!sending) return;
    put(sending);
    const after = answered(held.current, sending.press, await postPress(token, {...body, press: sending.press} as GoalPress));
    if (after === held.current) return;
    put(after);
    if (after.at === 'done') onDone?.(after.said);
  };
  return {
    state,
    send,
    retry: () => void (held.current.at === 'failed' && send(held.current.body)),
    /** Nothing more to press: on its way, or taken and the page not yet told. */
    isOff: state.at === 'sending' || state.at === 'done',
    isSending: state.at === 'sending',
  };
}
export type Press = ReturnType<typeof usePress>;

/** A press the hub did not take. `again`: a button to repeat it, where the first one is gone or moved. */
export function Failed({press, again = true}: {press: Press; again?: boolean}) {
  const {isMobile} = useAppShellMobile();
  if (press.state.at !== 'failed') return null;
  const {error, newest} = press.state;
  return (
    <Banner
      status="error"
      title={`Not saved: ${error}`}
      description={newest && `The words now, version ${newest.version}: “${newest.text}”`}
      endContent={again ? <Button size={isMobile ? 'md' : 'sm'} variant="primary" label="Try again" onClick={press.retry} /> : undefined}
    />
  );
}

/** A window over the page. It closes by itself once the hub took the press. */
function Window({title, onClose, children, isWide}: {title: string; onClose: () => void; children: ReactNode; isWide?: boolean}) {
  const {isMobile} = useAppShellMobile();
  return (
    <Dialog isOpen purpose="form" onOpenChange={open => !open && onClose()} aria-label={title} width={isMobile ? 'calc(100vw - var(--spacing-8))' : isWide ? 720 : 560} padding={5}>
      <VStack gap={4}>
        <Heading level={3} accessibilityLevel={2}>{title}</Heading>
        {children}
      </VStack>
    </Dialog>
  );
}

const Foot = ({onClose, label, press, isOff, onPress}: {onClose: () => void; label: string; press: Press; isOff?: boolean; onPress: () => void}) => (
  <HStack gap={2} hAlign="end" wrap="wrap">
    <Button label="Cancel" variant="ghost" onClick={onClose} />
    <Button label={label} variant="primary" isDisabled={isOff || press.isOff} isLoading={press.isSending} onClick={onPress} />
  </HStack>
);

type Choice = {value: string; label: string; section?: string};

/**
 * One of several. A menu, not the library's Selector: the board's first screen imports that one
 * without using it, so a late use would add its code to the first download (#2166).
 */
function Pick({name, choices, value, onChange}: {name: string; choices: Choice[]; value?: string; onChange: (value: string) => void}) {
  const {isMobile} = useAppShellMobile();
  const item = (c: Choice) => ({label: c.label, onClick: () => onChange(c.value)});
  const sections = [...new Set(choices.flatMap(c => c.section ?? []))];
  return (
    <DropdownMenu
      button={{label: `${name}: ${choices.find(c => c.value === value)?.label ?? 'choose one'}`, variant: 'secondary', size: isMobile ? 'lg' : 'md'}}
      menuMaxHeight={320}
      items={sections.length ? sections.map(title => ({type: 'section' as const, title, items: choices.filter(c => c.section === title).map(item)})) : choices.map(item)}
    />
  );
}

const Note = ({children}: {children: string}) => <Text type="supporting" color="secondary" display="block" wordBreak="break-word">{children}</Text>;

type WindowProps = {goal: GoalPage; token: string; onClose: () => void};

function Reword({goal, token, onClose}: WindowProps) {
  const [text, setText] = useState(goal.words.text);
  const [known, setKnown] = useState(goal.words.known ?? '');
  const [why, setWhy] = useState('');
  const press = usePress(token);
  // Refused for older words: the next press stands on the ones the hub gave back.
  const on = (press.state.at === 'failed' && press.state.newest?.version) || goal.words.version;
  return (
    <Window title="Reword the goal" onClose={onClose}>
      <TextArea label="What should be true in the end" value={text} onChange={setText} rows={3} maxLength={MAX_CHARS.text} />
      <TextArea label="How we will know it" value={known} onChange={setKnown} rows={3} maxLength={MAX_CHARS.known} />
      <TextArea label="Why (you can leave it empty)" value={why} onChange={setWhy} rows={1} maxLength={MAX_CHARS.why} />
      <Note>{`This makes version ${on + 1}. It counts at once, and the lead is told. The old words stay in the history.`}</Note>
      <Failed press={press} again={false} />
      <Foot onClose={onClose} press={press} label="Save" isOff={!text.trim()} onPress={() => void press.send({do: 'reword', goal: goal.id, on, text: text.trim(), known: known.trim(), why: why.trim() || undefined}, onClose)} />
    </Window>
  );
}

function Move({goal, goals, token, onClose}: WindowProps & {goals: GoalsBoard}) {
  const [to, setTo] = useState(goal.project);
  const press = usePress(token);
  return (
    <Window title="Move the goal" onClose={onClose}>
      <Pick name="Project" choices={goals.projects.map(p => ({value: p.name, label: p.name}))} value={to} onChange={setTo} />
      <Note>Its tasks stay in their own repositories. Its questions and decisions then show under the new project.</Note>
      <Failed press={press} again={false} />
      <Foot onClose={onClose} press={press} label="Save" isOff={to === goal.project} onPress={() => void press.send({do: 'move', goal: goal.id, project: to}, onClose)} />
    </Window>
  );
}

function End({goal, outcome, token, onClose}: WindowProps & {outcome: 'reached' | 'dropped'}) {
  const press = usePress(token);
  const open = goal.counts.all - goal.counts.done;
  return (
    <Window title={outcome === 'reached' ? 'Close this goal as reached?' : 'Give this goal up?'} onClose={onClose}>
      <Words>{goal.words.text}</Words>
      <Note>{`${open ? `${plural(open, 'open task')} ${open === 1 ? 'stays open and becomes' : 'stay open and become'} work with no goal. Nothing is cancelled. ` : ''}You can open it again later.`}</Note>
      <Failed press={press} again={false} />
      <Foot onClose={onClose} press={press} label={outcome === 'reached' ? 'Yes, close it' : 'Give it up'} onPress={() => void press.send({do: 'close', goal: goal.id, outcome}, onClose)} />
    </Window>
  );
}

/** "Change" on a goal's page; an ended goal has "Open it again" instead. */
export function ChangeGoal({goal, goals, token}: {goal: GoalPage; goals: GoalsBoard; token: string}) {
  const {isMobile} = useAppShellMobile();
  const [open, setOpen] = useState<'reword' | 'move' | 'reached' | 'dropped' | null>(null);
  const reopen = usePress(token);
  const size = isMobile ? ('md' as const) : ('sm' as const);
  if (goal.phase === 'reached' || goal.phase === 'dropped') {
    return (
      <VStack gap={2} hAlign="end">
        <Button size={size} variant="secondary" label="Open it again" isDisabled={reopen.isOff} isLoading={reopen.isSending} onClick={() => void reopen.send({do: 'reopen', goal: goal.id})} />
        <Failed press={reopen} />
      </VStack>
    );
  }
  const close = () => setOpen(null);
  const props = {goal, token, onClose: close};
  return (
    <>
      <DropdownMenu
        button={{label: 'Change', variant: 'secondary', size}}
        alignment="end"
        items={[
          {label: 'Reword', onClick: () => setOpen('reword')},
          ...(goals.projects.length > 1 ? [{label: 'Move to another project', onClick: () => setOpen('move')}] : []),
          {label: 'Close it myself', onClick: () => setOpen('reached')},
          {label: 'Give it up', onClick: () => setOpen('dropped')},
        ]}
      />
      {open === 'reword' && <Reword {...props} />}
      {open === 'move' && <Move {...props} goals={goals} />}
      {(open === 'reached' || open === 'dropped') && <End {...props} outcome={open} />}
    </>
  );
}

export function Accept({goal, token}: {goal: GoalPage; token: string}) {
  const {isMobile} = useAppShellMobile();
  const press = usePress(token);
  return (
    <>
      <Button size={isMobile ? 'md' : 'sm'} variant="primary" label="Accept" isDisabled={press.isOff} isLoading={press.isSending} onClick={() => void press.send({do: 'accept', goal: goal.id, version: goal.words.version})} />
      <Failed press={press} />
    </>
  );
}

function GiveWindow({goal, lead, goals, token, onClose, onGiven}: {goal: GoalName; lead?: string; goals: GoalsBoard; token: string; onClose: () => void; onGiven: (said?: 'coordinator') => void}) {
  const [to, setTo] = useState('coordinator');
  const press = usePress(token);
  const has = (agent: string) => goals.rows.filter(r => r.lead?.agent === agent).length;
  const options = [
    {value: 'coordinator', label: 'The coordinator chooses'},
    ...goals.leads.filter(l => l !== lead).map(l => ({value: l, label: `${short(l)}: ${has(l) ? plural(has(l), 'goal') : 'no goal'}`})),
  ];
  return (
    <Window title="Who answers for this goal?" onClose={onClose}>
      <Text color="secondary" display="block" wordBreak="break-word">{goal.text}</Text>
      <Pick name="Lead" choices={options} value={to} onChange={setTo} />
      <Note>The coordinator may also start a new lead. The new one gets the goal, its tasks and its decisions. The board says that this lead has not confirmed the words until it does.</Note>
      <Failed press={press} again={false} />
      <Foot onClose={onClose} press={press} label="Give" onPress={() => void press.send({do: 'give', goal: goal.id, lead: to === 'coordinator' ? undefined : to}, said => (onGiven(said), onClose()))} />
    </Window>
  );
}

/** "Give to a lead", and the word that the coordinator was asked to choose. */
export function GiveGoal({goal, lead, goals, token}: {goal: GoalName; lead?: string; goals: GoalsBoard; token: string}) {
  const {isMobile} = useAppShellMobile();
  const [isOpen, setOpen] = useState(false);
  const [isAsked, setAsked] = useState(false);
  return (
    <>
      {isAsked ? <Dim>The coordinator was asked</Dim> : (
        <Button size={isMobile ? 'md' : 'sm'} variant="secondary" label={lead ? 'Give to another' : 'Give to a lead'} onClick={() => setOpen(true)} />
      )}
      {isOpen && <GiveWindow goal={goal} lead={lead} goals={goals} token={token} onClose={() => setOpen(false)} onGiven={said => setAsked(said === 'coordinator')} />}
    </>
  );
}

/** One side of a change: taken words are crossed out, new ones are bold and underlined. */
const Side = ({label, runs}: {label: string; runs: Run[]}) => (
  <VStack gap={0.5} style={{minWidth: 0}}>
    <Dim>{label}</Dim>
    <Words>
      {runs.map((run, at) => (
        <span key={at}>
          {run.mark === 'gone' ? <del style={{color: 'var(--color-text-secondary)'}}>{run.text}</del> : run.mark === 'new' ? <ins style={{fontWeight: 700}}>{run.text}</ins> : run.text}{' '}
        </span>
      ))}
    </Words>
  </VStack>
);

export function CompareWords({diff, labels}: {diff: Compare; labels: [string, string]}) {
  const {isMobile} = useAppShellMobile();
  return (
    <VStack gap={3}>
      {([['The goal', diff.text], ['Reached when', diff.known]] as const).map(([name, field]) => (
        <VStack key={name} gap={1}>
          <Text weight="semibold">{field ? name : `${name}: not changed`}</Text>
          {field && (
            <div style={{display: 'grid', gridTemplateColumns: isMobile ? 'minmax(0, 1fr)' : 'repeat(2, minmax(0, 1fr))', gap: isMobile ? 'var(--spacing-3)' : 'var(--spacing-8)'}}>
              <Side label={labels[0]} runs={field.was} />
              <Side label={labels[1]} runs={field.now} />
            </div>
          )}
        </VStack>
      ))}
    </VStack>
  );
}

/** The window of "Take this one again". */
export function TakeAgain({goal, version, current, diff, token, onClose}: {goal: string; version: number; current: number; diff: Compare; token: string; onClose: () => void}) {
  const press = usePress(token);
  return (
    <Window title={`Take version ${version} again?`} onClose={onClose} isWide>
      <CompareWords diff={diff} labels={[`Now, version ${current}`, `Then, version ${current + 1}`]} />
      <Note>{`It becomes version ${current + 1}. The older versions stay in the history. The lead is told.`}</Note>
      <Failed press={press} again={false} />
      <Foot onClose={onClose} press={press} label={`Make it version ${current + 1}`} onPress={() => void press.send({do: 'again', goal, on: current, version}, onClose)} />
    </Window>
  );
}

/** A lead's change to the person's words. Nothing changes until they say yes. */
export function ChangeAsked({goal, change, token, now}: {goal: GoalPage; change: NonNullable<GoalPage['change']>; token: string; now: number}) {
  const [isNo, setNo] = useState(false);
  const [words, setWords] = useState('');
  const press = usePress(token);
  const answer = {goal: goal.id, proposal: change.proposal};
  return (
    <Card padding={5}>
      <VStack gap={4}>
        <VStack gap={1}>
          <Heading level={3} accessibilityLevel={2}>Change this goal?</Heading>
          <Dim>{`${short(change.by)} asks · ${dayTime(change.at)}, ${ago(change.at, now)}`}</Dim>
        </VStack>
        <Text display="block" wordBreak="break-word" style={{maxWidth: '75ch'}}><b>Why: </b>{change.why}</Text>
        <CompareWords diff={change.diff} labels={[`Now, version ${change.on}`, `After your yes, version ${change.on + 1}`]} />
        <Failed press={press} />
        {isNo ? (
          <VStack gap={2}>
            <TextArea label="Why not?" value={words} onChange={setWords} rows={2} maxLength={MAX_CHARS.words} placeholder="The lead gets your words, and the goal stays as it is." />
            <HStack gap={2} wrap="wrap">
              <Button label="Send to the lead" variant="primary" isDisabled={press.isOff || !words.trim()} isLoading={press.isSending} onClick={() => void press.send({do: 'change-no', ...answer, words: words.trim()})} />
              <Button label="Keep it without a reason" variant="secondary" isDisabled={press.isOff} onClick={() => void press.send({do: 'change-no', ...answer})} />
              <Button label="Back" variant="ghost" onClick={() => setNo(false)} />
            </HStack>
          </VStack>
        ) : (
          <HStack gap={2} wrap="wrap">
            <Button label="Yes, change the goal" variant="primary" isDisabled={press.isOff} isLoading={press.isSending} onClick={() => void press.send({do: 'change-yes', ...answer})} />
            <Button label="No, keep it…" variant="secondary" isDisabled={press.isOff} onClick={() => setNo(true)} />
          </HStack>
        )}
        {!isNo && <Dim>{`Until you answer, the work goes on by version ${change.on}.`}</Dim>}
      </VStack>
    </Card>
  );
}

/** The lead's proposal to close a goal, to accept or to send back. */
export function CloseAsked({goal, closing, token, now}: {goal: GoalPage; closing: NonNullable<GoalPage['closing']>; token: string; now: number}) {
  const {isMobile} = useAppShellMobile();
  const [isNo, setNo] = useState(false);
  const [words, setWords] = useState('');
  const press = usePress(token);
  const {left} = closing;
  return (
    <Card padding={5}>
      <VStack gap={4}>
        <VStack gap={1}>
          <Heading level={3} accessibilityLevel={2}>Is this goal reached?</Heading>
          <Dim>{`${short(closing.by)} says yes, for version ${closing.version} · ${dayTime(closing.at)}, ${ago(closing.at, now)}`}</Dim>
        </VStack>
        <VStack gap={1}>
          <Text weight="semibold">What was reached</Text>
          <List listStyle="disc" density="compact">{closing.reached.map(r => <ListItem key={r} label={<Words>{r}</Words>} />)}</List>
        </VStack>
        {left.length > 0 && (
          <VStack gap={1}>
            <Text weight="semibold">{`Not done: ${plural(left.length, 'task')}`}</Text>
            {left.map(t => (
              <HStack key={t.title} gap={2} vAlign="center" wrap="wrap">
                <HStack gap={2} vAlign="center" style={{maxWidth: '100%'}}>
                  <Shape state="idle" label="not done" />
                  <Text style={{minWidth: 0}} wordBreak="break-word">{t.title}</Text>
                </HStack>
                {t.url && t.ref && <ExtLink type="supporting" href={t.url} style={isMobile ? TALL : undefined}>{t.ref}</ExtLink>}
              </HStack>
            ))}
            {closing.why && <Dim>{`The lead: “${closing.why}”`}</Dim>}
            <Words>{`If you close the goal, ${left.length === 1 ? 'this task stays open and becomes' : 'these tasks stay open and become'} work with no goal. Nothing is cancelled.`}</Words>
          </VStack>
        )}
        <Failed press={press} />
        {isNo ? (
          <VStack gap={2}>
            <TextArea label="What is missing?" value={words} onChange={setWords} rows={2} maxLength={MAX_CHARS.words} placeholder="The lead gets your words, and the goal stays open." />
            <HStack gap={2} wrap="wrap">
              <Button label="Send to the lead" variant="primary" isDisabled={press.isOff || !words.trim()} isLoading={press.isSending} onClick={() => void press.send({do: 'not-yet', goal: goal.id, proposal: closing.proposal, words: words.trim()})} />
              <Button label="Back" variant="ghost" onClick={() => setNo(false)} />
            </HStack>
          </VStack>
        ) : (
          <HStack gap={2} wrap="wrap">
            <Button label="Yes, close the goal" variant="primary" isDisabled={press.isOff} isLoading={press.isSending} onClick={() => void press.send({do: 'close', goal: goal.id, outcome: 'reached', proposal: closing.proposal})} />
            <Button label="Not yet…" variant="secondary" isDisabled={press.isOff} onClick={() => setNo(true)} />
          </HStack>
        )}
        {!isNo && <Dim>You can open it again later.</Dim>}
      </VStack>
    </Card>
  );
}

/** "Put under a goal", for a task that has none. */
export function PutUnder({task, project, goals, token}: {task: {id: string; title: string}; project: string; goals: (GoalName & {project: string})[]; token: string}) {
  const {isMobile} = useAppShellMobile();
  const [isOpen, setOpen] = useState(false);
  const [to, setTo] = useState<string | undefined>();
  const press = usePress(token);
  // The task's own project first.
  const options = [...goals].sort((a, b) => Number(b.project === project) - Number(a.project === project)).map(g => ({value: g.id, label: g.text, section: g.project}));
  return (
    <>
      <Button size={isMobile ? 'md' : 'sm'} variant="secondary" label="Put under a goal" isDisabled={!goals.length || press.state.at === 'done'} onClick={() => setOpen(true)} />
      {isOpen && (
        <Window title="Which goal is this part of?" onClose={() => setOpen(false)}>
          <Text color="secondary" display="block" wordBreak="break-word">{task.title}</Text>
          <Pick name="Goal" choices={options} value={to} onChange={setTo} />
          <Note>Its questions and answers move with it.</Note>
          <Failed press={press} again={false} />
          <Foot onClose={() => setOpen(false)} press={press} label="Save" isOff={!to} onPress={() => void press.send({do: 'task', task: task.id, goal: to}, () => setOpen(false))} />
        </Window>
      )}
    </>
  );
}
