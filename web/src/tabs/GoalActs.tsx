// What a person does to a goal (#2166): the presses, their windows, and the two cards a lead's
// proposal shows. A press is `goalsPress.ts`; the hub decides what it does.
import {useEffect, useRef, useState, type ReactNode, useLayoutEffect} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Banner} from '@astryxdesign/core/Banner';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {Dialog} from '@astryxdesign/core/Dialog';
import {DropdownMenu} from '@astryxdesign/core/DropdownMenu';
import {Icon} from '@astryxdesign/core/Icon';
import {Link} from '@astryxdesign/core/Link';
import {HStack, Layout, LayoutContent, LayoutFooter, LayoutHeader, VStack} from '@astryxdesign/core/Layout';
import {List, ListItem} from '@astryxdesign/core/List';
import {Selector} from '@astryxdesign/core/Selector';
import {Heading, Text} from '@astryxdesign/core/Text';
import {TextArea} from '@astryxdesign/core/TextArea';
import {useToast} from '@astryxdesign/core/Toast';
import {Ellipsis} from 'lucide-react';
import {pressId} from '../answers.ts';
import {ExtLink} from '../ExtLink.tsx';
import {TextInput} from '@astryxdesign/core/TextInput';
import {RadioList, RadioListItem} from '@astryxdesign/core/RadioList';
import {cardOf, keepWords, useKept, wordsArrived, wordsPlace} from '../inboxStore.ts';
import {MAX_CHARS, type Compare, type GoalPage, type GoalPress, type Run} from '../goals.ts';
import {answered, postPress, pressed, type Answered, type PressBody, type Pressing} from '../goalsPress.ts';
import {ago, dayTime, plural, short} from '../goalsView.ts';
import {Dim, Shape, TALL, Words} from './goalParts.tsx';

/** `told`: what the page holds of the thing pressed on, where a taken press may be followed by
 *  another: once the page is told anew, the buttons take a press again. */
export function usePress(token: string, told?: string) {
  const toast = useToast();
  const [state, setState] = useState<Pressing>({at: 'idle'});
  // Read by a second click before the page is drawn again.
  const held = useRef(state);
  const put = (next: Pressing) => {
    held.current = next;
    setState(next);
  };
  // Kept for `retry`: what follows a press follows its repeat too.
  const then = useRef<(reply: Extract<Answered, {ok: true}>) => void>(undefined);
  const sentOn = useRef(told);
  const send = async (body: PressBody, onDone?: (reply: Extract<Answered, {ok: true}>) => void) => {
    const isTold = held.current.at === 'done' && sentOn.current !== told;
    const sending = pressed(isTold ? {at: 'idle'} : held.current, body, pressId);
    if (!sending) return;
    then.current = onDone;
    sentOn.current = told;
    put(sending);
    const reply = await postPress(token, {...body, press: sending.press} as GoalPress);
    const after = answered(held.current, sending.press, reply);
    if (after === held.current) return;
    put(after);
    if (after.at !== 'done') return;
    // Said here, as the window that asked is gone with the press.
    // With no lead named, a give asks the coordinator for one (`goals.ts`); else it is told.
    if (after.said === 'coordinator') toast({body: body.do === 'give' ? 'The coordinator was asked' : 'The coordinator was told'});
    onDone?.(reply as Extract<Answered, {ok: true}>);
  };
  return {
    state,
    send,
    /** `retry` with other words: what follows the first press follows this one. */
    resend: (body: PressBody) => void send(body, then.current),
    retry: () => void (held.current.at === 'failed' && send(held.current.body, then.current)),
    /** Nothing more to press: on its way, or taken and the page not yet told. */
    isOff: state.at === 'sending' || (state.at === 'done' && sentOn.current === told),
    isSending: state.at === 'sending',
  };
}
export type Press = ReturnType<typeof usePress>;
/** Told how a card's press stands, where more than the card has to know it ("Needs you"). */
export type OnPress = (at: Pressing['at']) => void;
const useTold = ({state: {at}}: Press, onPress?: OnPress) => useEffect(() => onPress?.(at), [at]);

/** A press the hub did not take. `again`: a button to repeat it, where the first one is gone or moved. */
export function Failed({press, again = true, lead, onClose, typed, resend, now}: {press: Press; again?: boolean; lead?: string; onClose?: () => void; /** The words in the field now, and how a press with them is sent: “Try again” never sends older ones. */ typed?: string; resend?: (body: PressBody) => void; /** In place of `typed` where the words are not the body's `words`: the press as the fields stand now, none where they are empty. */ now?: (body: PressBody) => PressBody | undefined}) {
  const {isMobile} = useAppShellMobile();
  if (press.state.at !== 'failed') return null;
  const {error, newest} = press.state;
  // The hub's reason for a give that is done already (`has_already`).
  const has = /^(agent:\S+) has goal:\S+ already( and asks to close it\b.*)?$/.exec(error);
  if (has && onClose) {
    return <Banner status="error" title={`Not given: ${short(has[1]!)} leads this goal already.`} endContent={<Button size={isMobile ? 'md' : 'sm'} variant="primary" label="Close" onClick={onClose} />} />;
  }
  const {body} = press.state;
  const words = 'words' in body && body.words && resend ? typed : undefined;
  // With the field emptied there is nothing to send again: the buttons beside it say the rest.
  const next = now ? now(body) : words === undefined ? body : words ? ({...body, words} as PressBody) : undefined;
  const retry = !again || !next ? undefined : next === body ? press.retry : () => (resend ?? press.resend)(next);
  return <NotSaved lead={lead} error={error} words={newest && `The words now, version ${newest.version}: “${newest.text}”`} onRetry={retry} />;
}

/** The hub's reasons that a person cannot act on as they are worded. Any other stays as it says it.
 *  `isFinal`: the same press cannot succeed, so it is not offered again. */
function plain(error: string): {title: string; at?: string; isFinal?: true; isHosts?: true} | undefined {
  if (error === 'this release does not write that yet') return {title: 'Not sent: this version of agent-fleet cannot do it yet.', isFinal: true};
  const older = /^update agent-fleet on (.+) first: it runs another build than the hub$/.exec(error)?.[1]?.split(', ');
  if (older) {
    const names = older.map(n => `“${n}”`).join(', ');
    return {title: `Not saved: the ${older.length > 1 ? `computers ${names} run` : `computer ${names} runs`} another version of agent-fleet. Update ${older.length > 1 ? 'them' : 'it'} first.`, isHosts: true};
  }
  // Of a mistake only its place is shown: other words of it may be the file's, which may hold a secret.
  if (error.startsWith('fleet.toml cannot be read') || error === 'your settings file has a mistake') {
    const [, line, column] = / at line (\d+), column (\d+)$/.exec(error) ?? [];
    return {title: 'Not saved: your settings file has a mistake.', at: line && `Line ${line}, column ${column}.`};
  }
}

export function NotSaved({error, words, onRetry, lead = 'Not saved:'}: {error: string; words?: string; onRetry?: () => void; /** What did not happen. */ lead?: string}) {
  const {isMobile} = useAppShellMobile();
  const said = plain(error);
  return (
    <Banner
      status="error"
      title={said?.title ?? `${lead} ${error}`}
      description={said?.isHosts ? <Link href="#hosts" type="supporting" hasUnderline>Hosts</Link> : said?.at ?? words}
      endContent={onRetry && !said?.isFinal ? <Button size={isMobile ? 'md' : 'sm'} variant="primary" label="Try again" onClick={onRetry} /> : undefined}
    />
  );
}

/** A window over the page, closed by itself once the hub took the press. Its middle scrolls on a
 *  short screen; the title and `foot` stay. */
export function Window({title, onClose, children, foot}: {title: string; onClose: () => void; children: ReactNode; foot: ReactNode}) {
  const {isMobile} = useAppShellMobile();
  return (
    <Dialog isOpen purpose="form" onOpenChange={open => !open && onClose()} aria-label={title} width={isMobile ? 'calc(100vw - var(--spacing-8))' : 560} maxHeight="85dvh" padding={0}>
      <Layout
        header={<LayoutHeader padding={5}><Heading level={3} accessibilityLevel={2}>{title}</Heading></LayoutHeader>}
        content={<LayoutContent padding={5} style={{paddingBlock: 0}}><VStack gap={4}>{children}</VStack></LayoutContent>}
        footer={<LayoutFooter padding={5}><VStack gap={3}>{foot}</VStack></LayoutFooter>}
      />
    </Dialog>
  );
}

export const Foot = ({onClose, label, press, isOff, onPress}: {onClose: () => void; label: string; press: Press; isOff?: boolean; onPress: () => void}) => (
  <HStack gap={2} hAlign="end" wrap="wrap">
    <Button label="Cancel" variant="ghost" onClick={onClose} />
    <Button label={label} variant="primary" isDisabled={isOff || press.isOff} isLoading={press.isSending} onClick={onPress} />
  </HStack>
);

export const Note = ({children}: {children: string}) => <Text type="supporting" color="secondary" display="block" wordBreak="break-word">{children}</Text>;

/** Whether a lead is there to be told: not on a goal with none, or with one that is gone. */
export const hasLead = (goal: Pick<GoalPage, 'lead'>) => !!goal.lead && !goal.lead.gone;

type WindowProps = {goal: GoalPage; token: string; onClose: () => void};
/** What rewording and accepting read of a goal: a goal's page has it, and so can a line of the Inbox. */
export type Wording = Pick<GoalPage, 'id' | 'phase' | 'lead'> & {words: {version: number; text: string; known?: string}};

/** "Add a link" on a goal's page. */
export function AddLink({goal, token, onClose}: {goal: string; token: string; onClose: () => void}) {
  const [url, setUrl] = useState('');
  const [title, setTitle] = useState('');
  const [role, setRole] = useState('related');
  const press = usePress(token);
  const add = () => void press.send({do: 'link', goal, url: url.trim(), title: title.trim() || undefined, source: role === 'source' || undefined}, onClose);
  return (
    <Window title="Add a link" onClose={onClose} foot={<><Failed press={press} again={false} /><Foot onClose={onClose} press={press} label="Add" isOff={!url.trim()} onPress={add} /></>}>
      <TextInput label="Link" value={url} onChange={setUrl} />
      <TextInput label="Name" placeholder="Shown instead of the address" value={title} onChange={setTitle} />
      <RadioList label="What it is" value={role} onChange={setRole}>
        <RadioListItem value="source" label="Source" description="Where the goal comes from" />
        <RadioListItem value="related" label="Related" description="Worth reading beside it" />
      </RadioList>
    </Window>
  );
}

/** It stands on the words it was opened with: what somebody else writes meanwhile is shown here,
 *  and only a refusal that showed the newest words moves it on to them. */
export function Reword({goal, token, onClose}: {goal: Wording; token: string; onClose: () => void}) {
  const [opened] = useState(goal.words);
  // What was typed before is there again, on the version it was written on (#2724).
  const place = wordsPlace('reword', goal.id);
  const typed = useKept().cards[place];
  const text = typed?.draft ?? opened.text;
  const known = typed?.known ?? opened.known ?? '';
  const why = typed?.why ?? '';
  // Opened on words typed before: they look like the goal's own unless said.
  const [isFromBefore] = useState(() => !!cardOf(place).base);
  const press = usePress(token);
  // Who writes a proposed goal's words wants the goal: one press does both.
  const isProposed = goal.phase === 'proposed';
  const refused = press.state.at === 'failed' ? press.state.newest : undefined;
  const [base, setBase] = useState<{version: number; text: string; known?: string}>(() => cardOf(place).base ?? opened);
  if (refused && refused.version > base.version) setBase(refused);
  const newer = goal.words.version > base.version ? goal.words : undefined;
  const isSame = text.trim() === base.text && known.trim() === (base.known ?? '');
  const on = base.version;
  const change = (next: {draft?: string; known?: string; why?: string}) => {
    const all = {draft: text, known, why, ...next};
    const isAsOpened = all.draft === opened.text && all.known === (opened.known ?? '') && !all.why;
    keepWords(place, isAsOpened ? null : {...all, base: {version: base.version, text: base.text, known: base.known}});
  };
  const save = () => {
    const sent = cardOf(place);
    void press.send({do: 'reword', goal: goal.id, on, text: text.trim(), known: known.trim(), why: why.trim() || undefined, accept: isProposed || undefined}, () => {
      wordsArrived(place, sent);
      onClose();
    });
  };
  // Cancel forgets the words; a window closed by Escape or beside it keeps them.
  const cancel = () => {
    keepWords(place, null);
    onClose();
  };
  return (
    <Window title="Reword the goal" onClose={onClose} foot={<><Failed press={press} again={false} /><Foot onClose={cancel} press={press} label={isProposed ? 'Save and start' : 'Save'} isOff={!text.trim() || (isSame && !isProposed)} onPress={save} /></>}>
      {newer && <Banner status="warning" title={`New words came while you wrote: version ${newer.version}`} description={`“${newer.text}”${newer.known ? ` Reached when: ${newer.known}` : ''}`} />}
      <TextArea label="What should be true in the end" value={text} onChange={draft => change({draft})} rows={3} maxLength={MAX_CHARS.text} />
      {isFromBefore && typed && <Note>Your words from before, not saved</Note>}
      <TextArea label="How we will know it" value={known} onChange={known => change({known})} rows={3} maxLength={MAX_CHARS.known} />
      <TextArea label="Why (you can leave it empty)" value={why} onChange={why => change({why})} rows={1} maxLength={MAX_CHARS.why} />
      <Note>{`This makes version ${on + 1}${isProposed ? ' and accepts the goal' : ''}. It counts at once${isProposed ? ', and the work goes by these words' : hasLead(goal) ? ', and the lead is told' : ''}. The old words stay in the history.`}</Note>
    </Window>
  );
}

function End({goal, outcome, token, onClose}: WindowProps & {outcome: 'reached' | 'dropped'}) {
  const press = usePress(token);
  const open = goal.counts.all - goal.counts.done;
  return (
    <Window title={outcome === 'reached' ? 'Close this goal as reached?' : 'Give this goal up?'} onClose={onClose} foot={<><Failed press={press} again={false} /><Foot onClose={onClose} press={press} label={outcome === 'reached' ? 'Yes, close it' : 'Give it up'} onPress={() => void press.send({do: 'close', goal: goal.id, outcome}, onClose)} /></>}>
      <Words>{goal.words.text}</Words>
      {open > 0 && <Note>{`${plural(open, 'open task')} ${open === 1 ? 'stays open and becomes' : 'stay open and become'} work with no goal. Nothing is cancelled.`}</Note>}
    </Window>
  );
}

/** Not a lead's name: an agent id has a colon. */
const ANY = '-';

/** "Give to another": a lead that is up, or the coordinator's choice. */
export function Give({goal, leads, token, onClose}: {goal: Pick<GoalPage, 'id' | 'lead'> & {words: {version: number; text: string}}; leads: string[]; token: string; onClose: () => void}) {
  const [lead, setLead] = useState(ANY);
  const press = usePress(token);
  const others = leads.filter(agent => agent !== goal.lead?.agent);
  return (
    <Window title="Who answers for this goal?" onClose={onClose} foot={<><Failed press={press} again={false} onClose={onClose} /><Foot onClose={onClose} press={press} label="Give" onPress={() => void press.send({do: 'give', goal: goal.id, lead: lead === ANY ? undefined : lead}, onClose)} /></>}>
      <Words>{goal.words.text}</Words>
      <Selector label="Lead" value={lead} onChange={setLead} options={[{value: ANY, label: 'The coordinator chooses'}, ...others.map(agent => ({value: agent, label: short(agent)}))]} />
      <Note>{lead === ANY ? 'The coordinator picks a lead, or starts a new one.' : `${short(lead)} is told at once.`}</Note>
    </Window>
  );
}

function Move({goal, projects, token, onClose}: WindowProps & {projects: string[]}) {
  // Nothing is chosen for the person: a quick press would move it to whatever stands first.
  const [project, setProject] = useState<string>();
  const press = usePress(token);
  return (
    <Window title="Move to another project" onClose={onClose} foot={<><Failed press={press} again={false} /><Foot onClose={onClose} press={press} label="Move" isOff={!project} onPress={() => void press.send({do: 'move', goal: goal.id, project: project!}, onClose)} /></>}>
      <Words>{goal.words.text}</Words>
      <Selector label="Project" placeholder="Choose a project" value={project} onChange={setProject} options={projects.map(name => ({value: name, label: name}))} />
      <Note>Its tasks stay under it. The words and the lead stay.</Note>
    </Window>
  );
}

const STAGE_ACTS = {
  interview: {title: 'Ask me first', words: 'The lead asks you its questions. Nothing new starts before your yes to its summary. What runs goes on.'},
  skip: {title: 'Start without questions', words: 'Work on this goal may start at once, without the lead’s questions and without your yes to a summary.'},
  pause: {title: 'Pause', words: 'New work stops. What runs goes on.'},
} as const;
type StageAct = keyof typeof STAGE_ACTS;

/** The moves of a goal's stages (#3035) that the person may make from where it stands. */
function stageActs({stages, course, phase}: GoalPage): StageAct[] {
  // The hub moves no stage of a goal that is asked to be closed.
  if (!stages || phase !== 'open' || course?.state === 'paused') return [];
  const stage = course?.at.stage;
  if (!stage) return ['interview'];
  return stage === 'placed' || stage === 'interview' || stage === 'summary' ? ['skip', 'pause'] : ['interview', 'pause'];
}

function Stages({goal, act, token, onClose}: {goal: GoalPage; act: StageAct; token: string; onClose: () => void}) {
  const press = usePress(token);
  const [why, setWhy] = useState('');
  const [ends, setEnds] = useState('');
  const {title, words} = STAGE_ACTS[act];
  const isPause = act === 'pause';
  const send = () => void press.send({do: 'stages', goal: goal.id, act, ...(isPause && {why: why.trim(), ends: ends.trim()})}, onClose);
  return (
    <Window title={title} onClose={onClose} foot={<><Failed press={press} again={false} /><Foot onClose={onClose} press={press} label={title} isOff={isPause && (!why.trim() || !ends.trim())} onPress={send} /></>}>
      <Text>{words}</Text>
      {isPause && <TextArea label="Why" value={why} onChange={setWhy} rows={2} />}
      {isPause && <TextArea label="What ends the pause" value={ends} onChange={setEnds} rows={2} />}
    </Window>
  );
}

/** "Change" on a goal's page. An ended goal has none. `projects`: the ones the board has. */
export function ChangeGoal({goal, projects, token}: {goal: GoalPage; projects: string[]; token: string}) {
  const {isMobile} = useAppShellMobile();
  const [open, setOpen] = useState<'reached' | 'dropped' | 'move' | 'link' | StageAct | null>(null);
  const others = projects.filter(name => name !== goal.project);
  // A proposed goal has its own buttons, in the version line's place; a link it can still get.
  const isRunning = goal.phase === 'open' || goal.phase === 'closing';
  if (!isRunning && !goal.writes) return null;
  const props = {goal, token, onClose: () => setOpen(null)};
  return (
    <>
      <DropdownMenu
        button={{label: 'Change', variant: 'secondary', size: isMobile ? 'md' : 'sm'}}
        alignment="end"
        items={[
          ...(goal.writes ? [{label: 'Add a link', onClick: () => setOpen('link')}] : []),
          ...(isRunning ? stageActs(goal).map(act => ({label: STAGE_ACTS[act].title, onClick: () => setOpen(act)})) : []),
          ...(isRunning && others.length ? [{label: 'Move to another project', onClick: () => setOpen('move')}] : []),
          ...(isRunning ? [{label: 'Close it myself', onClick: () => setOpen('reached')}, {label: 'Give it up', onClick: () => setOpen('dropped')}] : []),
        ]}
      />
      {open === 'link' && <AddLink goal={goal.id} token={token} onClose={() => setOpen(null)} />}
      {(open === 'interview' || open === 'skip' || open === 'pause') && <Stages goal={goal} act={open} token={token} onClose={() => setOpen(null)} />}
      {open === 'move' && <Move {...props} projects={others} />}
      {(open === 'reached' || open === 'dropped') && <End {...props} outcome={open} />}
    </>
  );
}

export function Accept({goal, token, isQuiet, label = 'Yes, start'}: {goal: Wording; token: string; /** Among many lines, not the page's one press. */ isQuiet?: boolean; label?: string}) {
  const {isMobile} = useAppShellMobile();
  const press = usePress(token);
  return (
    <>
      <Button size={isMobile ? 'md' : 'sm'} variant={isQuiet ? 'secondary' : 'primary'} label={label} isDisabled={press.isOff} isLoading={press.isSending} onClick={() => void press.send({do: 'accept', goal: goal.id, version: goal.words.version})} />
      <Failed press={press} />
    </>
  );
}

/** A reached or dropped goal, open again. */
export function Reopen({goal, token}: {goal: {id: string}; token: string}) {
  const {isMobile} = useAppShellMobile();
  const press = usePress(token);
  return (
    <>
      <Button size={isMobile ? 'md' : 'sm'} variant="secondary" label="Reopen" isDisabled={press.isOff} isLoading={press.isSending} onClick={() => void press.send({do: 'reopen', goal: goal.id})} />
      <Failed press={press} />
    </>
  );
}

type Choice = {id: string; text: string};

/** The goal a task is under: one is chosen, and the hub moves it there. */
function UnderGoal({task, goals, token, onSent, onClose}: {task: {id: string; title: string}; goals: Choice[]; token: string; onSent?: () => void; onClose: () => void}) {
  const [goal, setGoal] = useState<string>();
  const press = usePress(token);
  return (
    <Window title="Put under a goal" onClose={onClose} foot={<><Failed press={press} again={false} /><Foot onClose={onClose} press={press} label="Put it there" isOff={!goal} onPress={() => void (onSent?.(), press.send({do: 'task', task: task.id, goal: goal!}, onClose))} /></>}>
      <Words>{task.title}</Words>
      <Selector label="Goal" placeholder="Choose a goal" value={goal} onChange={setGoal} options={goals.map(g => ({value: g.id, label: g.text}))} />
    </Window>
  );
}

/** On a task with no goal. */
export function PutUnder({task, goals, token}: {task: {id: string; title: string}; goals: Choice[]; token: string}) {
  const {isMobile} = useAppShellMobile();
  const [isOpen, setOpen] = useState(false);
  if (!goals.length) return null;
  return (
    <>
      <Button size={isMobile ? 'md' : 'sm'} variant="secondary" label="Put under a goal" onClick={() => setOpen(true)} />
      {isOpen && <UnderGoal task={task} goals={goals} token={token} onClose={() => setOpen(false)} />}
    </>
  );
}

/** On a goal's task: to another goal, or off this one. `goals`: the others. */
export function TaskGoal({task, goals, token}: {task: {id: string; title: string}; goals: Choice[]; token: string}) {
  const {isMobile} = useAppShellMobile();
  const [isOpen, setOpen] = useState(false);
  const press = usePress(token);
  const here = useRef<HTMLSpanElement>(null);
  const isMoved = useRef(false);
  const move = () => void (isMoved.current = true);
  // The row goes with the press: the focus goes to the next task's menu, else to the list.
  useLayoutEffect(() => {
    const mine = here.current;
    return () => {
      if (!isMoved.current || !mine) return;
      const all = [...document.querySelectorAll<HTMLElement>('[data-task-goal]')];
      const at = all.indexOf(mine);
      const next = all[at + 1] ?? all[at - 1];
      const list = mine.closest<HTMLElement>('[data-tasks]');
      setTimeout(() => ((next?.isConnected && next.querySelector('button')) || list)?.focus());
    };
  }, []);
  return (
    <span ref={here} data-task-goal="">
      <DropdownMenu
        button={{label: `Goal of “${task.title}”`, isIconOnly: true, icon: <Icon icon={Ellipsis} />, variant: 'ghost', size: isMobile ? 'md' : 'sm'}}
        hasChevron={false}
        alignment="end"
        items={[
          ...(goals.length ? [{label: 'Put under another goal', onClick: () => setOpen(true)}] : []),
          {label: 'Take it off this goal', onClick: () => void (move(), press.send({do: 'task', task: task.id}))},
        ]}
      />
      <Failed press={press} />
      {isOpen && <UnderGoal task={task} goals={goals} token={token} onSent={move} onClose={() => setOpen(false)} />}
    </span>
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

export function CompareWords({diff, labels, isChangedOnly}: {diff: Compare; labels: [string, string]; /** A field that did not change has no line. */ isChangedOnly?: boolean}) {
  const {isMobile} = useAppShellMobile();
  return (
    <VStack gap={3}>
      {([['The goal', diff.text], ['Reached when', diff.known]] as const).filter(([, field]) => field || !isChangedOnly).map(([name, field]) => (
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

/** A lead's change to the person's words. Nothing changes until they say yes. */
export function ChangeAsked({goal, change, token, now, onPress}: {onPress?: OnPress; goal: GoalPage; change: NonNullable<GoalPage['change']>; token: string; now: number}) {
  const place = wordsPlace('no', goal.id, change.proposal);
  const words = useKept().cards[place]?.draft ?? '';
  // Open where words wait in it.
  const [isNo, setNo] = useState(() => !!words);
  const press = usePress(token);
  useTold(press, onPress);
  const answer = {goal: goal.id, proposal: change.proposal};
  const send = (body: PressBody) => {
    const sent = cardOf(place);
    void press.send(body, () => wordsArrived(place, sent));
  };
  return (
    <Card padding={5}>
      <VStack gap={4}>
        <VStack gap={1}>
          <Heading level={3} accessibilityLevel={2}>Change this goal?</Heading>
          <Dim>{`${short(change.by)} asks · ${dayTime(change.at)}, ${ago(change.at, now)}`}</Dim>
        </VStack>
        <Text display="block" wordBreak="break-word" style={{maxWidth: '75ch'}}><b>Why: </b>{change.why}</Text>
        <CompareWords diff={change.diff} labels={[`Now, version ${change.on}`, `After your yes, version ${change.on + 1}`]} />
        <Failed press={press} typed={words.trim()} resend={send} />
        {isNo ? (
          <VStack gap={2}>
            <TextArea label="Why not?" value={words} onChange={draft => keepWords(place, draft ? {draft} : null)} rows={2} maxLength={MAX_CHARS.words} placeholder={hasLead(goal) ? 'The lead gets your words, and the goal stays as it is.' : 'The goal stays as it is.'} />
            <HStack gap={2} wrap="wrap">
              <Button label={hasLead(goal) ? 'Send to the lead' : 'Send'} variant="primary" isDisabled={press.isOff || !words.trim()} isLoading={press.isSending} onClick={() => send({do: 'change-no', ...answer, words: words.trim()})} />
              <Button label="Keep it without a reason" variant="secondary" isDisabled={press.isOff} onClick={() => send({do: 'change-no', ...answer})} />
              <Button label="Back" variant="ghost" onClick={() => setNo(false)} />
            </HStack>
          </VStack>
        ) : (
          <HStack gap={2} wrap="wrap">
            <Button label="Yes, change the goal" variant="primary" isDisabled={press.isOff} isLoading={press.isSending} onClick={() => send({do: 'change-yes', ...answer})} />
            <Button label="No, keep it…" variant="secondary" isDisabled={press.isOff} onClick={() => setNo(true)} />
          </HStack>
        )}
        {!isNo && <Dim>{`Until you answer, the work goes on by version ${change.on}.`}</Dim>}
      </VStack>
    </Card>
  );
}

/** The lead's proposal to close a goal, to accept or to send back. */
export function CloseAsked({goal, closing, token, now, onPress}: {onPress?: OnPress; goal: GoalPage; closing: NonNullable<GoalPage['closing']>; token: string; now: number}) {
  const {isMobile} = useAppShellMobile();
  const place = wordsPlace('missing', goal.id, closing.proposal);
  const words = useKept().cards[place]?.draft ?? '';
  const [isNo, setNo] = useState(() => !!words);
  const press = usePress(token);
  useTold(press, onPress);
  const {left} = closing;
  const send = (body: PressBody) => {
    const sent = cardOf(place);
    void press.send(body, () => wordsArrived(place, sent));
  };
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
            <Words>{`If you close the goal, ${left.length === 1 ? 'this task stays open and becomes' : 'these tasks stay open and become'} work with no goal. Nothing is cancelled.`}</Words>
          </VStack>
        )}
        {closing.why && <Dim>{`The lead: “${closing.why}”`}</Dim>}
        <Failed press={press} typed={words.trim()} resend={send} />
        {isNo ? (
          <VStack gap={2}>
            <TextArea label="What is missing?" value={words} onChange={draft => keepWords(place, draft ? {draft} : null)} rows={2} maxLength={MAX_CHARS.words} placeholder={hasLead(goal) ? 'The lead gets your words, and the goal stays open.' : 'The goal stays open.'} />
            <HStack gap={2} wrap="wrap">
              <Button label={hasLead(goal) ? 'Send to the lead' : 'Send'} variant="primary" isDisabled={press.isOff || !words.trim()} isLoading={press.isSending} onClick={() => send({do: 'not-yet', goal: goal.id, proposal: closing.proposal, words: words.trim()})} />
              <Button label="Back" variant="ghost" onClick={() => setNo(false)} />
            </HStack>
          </VStack>
        ) : (
          <HStack gap={2} wrap="wrap">
            <Button label="Yes, close the goal" variant="primary" isDisabled={press.isOff} isLoading={press.isSending} onClick={() => send({do: 'close', goal: goal.id, outcome: 'reached', proposal: closing.proposal})} />
            <Button label="Not yet…" variant="secondary" isDisabled={press.isOff} onClick={() => setNo(true)} />
          </HStack>
        )}
      </VStack>
    </Card>
  );
}
