// "What you told your leads" (#2584): what a lead wrote down as said by the person, the newest
// open on the goals page and all of them behind "All notes". "That is wrong" takes one back.
import {useEffect, useState} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {List, ListItem} from '@astryxdesign/core/List';
import {Skeleton} from '@astryxdesign/core/Skeleton';
import {Heading, Text} from '@astryxdesign/core/Text';
import {TextInput} from '@astryxdesign/core/TextInput';
import {pressId} from '../answers.ts';
import {GOAL_PATHS, type GoalsBoard, type Note, type Notes} from '../goals.ts';
import {postPress} from '../goalsPress.ts';
import {dayTime, short} from '../goalsView.ts';
import {askError, isSettled, useAsked} from '../useAsked.ts';
import {Failed, usePress} from './GoalActs.tsx';
import {Dim, Words} from './goalParts.tsx';

const TITLE = 'What you told your leads';
/** The most that stand open on the goals page. */
const OPEN = 3;
export const NOTES_ADDRESS = '#goals/notes';

/** `task:owner/repo/12` as `owner/repo#12`. */
const taskName = (id: string) => id.replace(/^task:/, '').replace(/\/(\d+)$/, '#$1');

function about(n: Note): string {
  if (n.task) return `About ${taskName(n.task.id)}${n.task.title ? `, ${n.task.title}` : ''}`;
  return n.goal ? `About the goal: ${n.goal.text}` : `About all of ${n.project}`;
}

/** The notes on screen are seen: they are not new the next time. */
function useSeen(ids: string[], token: string) {
  const key = ids.join(' ');
  useEffect(() => {
    if (key) void postPress(token, {do: 'seen', notes: key.split(' '), press: pressId()});
  }, [key, token]);
}

function Wrong({note, token, onStruck}: {note: Note; token: string; onStruck: (strike: string, coordinator: boolean) => void}) {
  const {isMobile} = useAppShellMobile();
  const press = usePress(token);
  return (
    <VStack gap={1} hAlign={isMobile ? 'start' : 'end'}>
      <Button size={isMobile ? 'md' : 'sm'} variant="secondary" label="That is wrong" isDisabled={press.isOff} isLoading={press.isSending} onClick={() => void press.send({do: 'strike', note: note.id}, reply => onStruck(reply.strike!, reply.said === 'coordinator'))} />
      <Failed press={press} />
    </VStack>
  );
}

/** Under a note said to be wrong. `told`: who the hub said it told, on this page. */
function Withdrawn({note, strike, told, token, onUndone}: {note: Note; strike: string; told?: string; token: string; onUndone: () => void}) {
  const {isMobile} = useAppShellMobile();
  const size = isMobile ? ('md' as const) : ('sm' as const);
  const undo = usePress(token);
  const tell = usePress(token);
  const [right, setRight] = useState('');
  const who = short(note.by);
  return (
    <VStack gap={2} hAlign="start">
      <HStack gap={2} vAlign="center" wrap="wrap">
        <Text>{told ? `Withdrawn. ${told} is told.` : 'Withdrawn.'}</Text>
        {(note.struck === undefined || note.canUndo) && <Button size={size} variant="ghost" label="Undo" isDisabled={undo.isOff} isLoading={undo.isSending} onClick={() => void undo.send({do: 'undo', strike}, onUndone)} />}
      </HStack>
      <Failed press={undo} />
      {tell.state.at === 'done' ? <Dim>{`${tell.state.said === 'coordinator' ? 'The coordinator' : who} was told.`}</Dim> : (
        <HStack gap={2} vAlign="end" wrap="wrap" style={{alignSelf: 'stretch', maxWidth: 560}}>
          <StackItem size="fill" style={{minWidth: 200}}>
            <TextInput label={`Tell ${who} what is right (if you like)`} value={right} onChange={setRight} />
          </StackItem>
          <Button size={isMobile ? 'md' : 'sm'} variant="secondary" label="Tell" isDisabled={tell.isOff || !right.trim()} isLoading={tell.isSending} onClick={() => void tell.send({do: 'tell', note: note.id, words: right.trim()})} />
        </HStack>
      )}
      <Failed press={tell} />
    </VStack>
  );
}

function NoteRow({note, token}: {note: Note; token: string}) {
  const {isMobile} = useAppShellMobile();
  // What a press here did, until the hub's list says the same.
  const [here, setHere] = useState<{strike: string | null; told?: string}>();
  const strike = here ? here.strike : (note.struck ?? null);
  const wrong = strike === null && <Wrong note={note} token={token} onStruck={(id, coordinator) => setHere({strike: id, told: coordinator ? 'The coordinator' : short(note.by)})} />;
  return (
    <ListItem
      align="first-line"
      label={
        <VStack gap={0.5}>
          {note.question && <Dim>{`Asked: ${note.question}`}</Dim>}
          <Dim>{about(note)}</Dim>
          <Words>
            <Text color="secondary">{`${short(note.by)} noted: `}</Text>
            <span style={strike === null ? undefined : {textDecoration: 'line-through'}}>
              <Text weight="semibold" color={strike === null ? undefined : 'secondary'}>{note.words}</Text>
            </span>
          </Words>
        </VStack>
      }
      description={
        <VStack gap={0.5} hAlign="stretch">
          <Dim>{`${note.project} · said in ${note.said === 'chat' ? 'chat' : 'Start new'} · ${dayTime(note.at)}`}</Dim>
          {strike !== null && <Withdrawn note={note} strike={strike} told={here?.told} token={token} onUndone={() => setHere({strike: null})} />}
          {isMobile && wrong}
        </VStack>
      }
      endContent={isMobile ? undefined : wrong || undefined}
    />
  );
}

/** On the goals page: the new ones open, or one line once they are seen. */
export function NewNotes({goals, token}: {goals: GoalsBoard; token: string}) {
  // Every one that was new while the page is open stays: seeing them does not fold them away
  // under the eye.
  const [kept] = useState(() => new Map<string, Note>());
  for (const n of goals.noted) kept.set(n.id, n);
  const open = [...kept.values()].sort((a, b) => b.at.localeCompare(a.at)).slice(0, OPEN);
  useSeen(goals.noted.map(n => n.id), token);
  if (!goals.notedAll) return null;
  const all = `All notes (${goals.notedAll})`;
  if (!open.length) {
    return <Dim>{`${TITLE}: `}<Link href={NOTES_ADDRESS} type="supporting" hasUnderline>{all}</Link></Dim>;
  }
  return (
    <VStack gap={2}>
      <Heading level={4} accessibilityLevel={2}>{TITLE}</Heading>
      <Dim>Your leads work by these. Nothing to do unless one is wrong.</Dim>
      <Card padding={0}>
        <List hasDividers density="balanced">
          {open.map(n => <NoteRow key={n.id} note={n} token={token} />)}
          <ListItem label={all} href={NOTES_ADDRESS} />
        </List>
      </Card>
    </VStack>
  );
}

/** `#goals/notes`: every note, of every project. */
export function NotesPage({token}: {token: string}) {
  const {isMobile} = useAppShellMobile();
  const page = useAsked<Notes>(GOAL_PATHS.notes, token, 3000);
  useSeen(page?.notes.filter(n => !n.struck).map(n => n.id) ?? [], token);
  return (
    <VStack gap={3}>
      <HStack><Link href="#goals">Goals</Link></HStack>
      <Heading level={isMobile ? 2 : 1} accessibilityLevel={1}>{TITLE}</Heading>
      <Dim>Your leads work by these. Nothing to do unless one is wrong.</Dim>
      {!page ? (
        isSettled(GOAL_PATHS.notes, token)
          ? <EmptyState headingLevel={2} title="No notes to show yet" description={`The hub says: ${askError(GOAL_PATHS.notes, token) ?? 'no answer'}. Asking again.`} />
          : <Skeleton height={20} width="100%" />
      ) : !page.notes.length ? <EmptyState headingLevel={2} isCompact title="No note yet" /> : (
        <Card padding={0}>
          <List hasDividers density="balanced">
            {page.notes.map(n => <NoteRow key={n.id} note={n} token={token} />)}
          </List>
        </Card>
      )}
    </VStack>
  );
}
