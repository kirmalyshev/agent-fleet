// The work agents propose (#2823): a card each, in the Inbox and on its project's page. "Start it as
// a goal" opens the words and makes the goal; what a press did is said on the card, where it was
// made.
import {useState} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {Heading, Text} from '@astryxdesign/core/Text';
import {TextArea} from '@astryxdesign/core/TextArea';
import {MAX_CHARS, type GoalsBoard} from '../goals.ts';
import {goalAddress, projectAddress, proposalsAddress, short, spelled} from '../goalsView.ts';
import {usePanes} from '../OpenPane.tsx';
import {Failed, Foot, usePress, Window, type Press} from './GoalActs.tsx';
import {Dim, Words} from './goalParts.tsx';

export type Suggestion = NonNullable<GoalsBoard['suggested']>['newest'][number];

/** What a press on this screen did to one. */
type Done = {did: 'started' | 'undone' | 'already'; goal?: string; /** The goal's words. */ text?: string} | {did: 'declined'; told?: string};

/** The cards a person pressed on stay where they are, with what came of it, though the hub lists
 *  them no more: a press, or its refusal, is read where it was made. */
export function useHeld(waiting: Suggestion[]) {
  const [held, setHeld] = useState<Record<string, {p: Suggestion; done?: Done}>>({});
  const shown = [...waiting.filter(p => !held[p.name]), ...Object.values(held).map(h => h.p)];
  return {
    shown: shown.sort((a, b) => b.at.localeCompare(a.at) || a.name.localeCompare(b.name)).map(p => ({p, done: held[p.name]?.done})),
    has: (name: string) => !!held[name],
    hold: (p: Suggestion, done?: Done) => setHeld(held => ({...held, [p.name]: {p, done: done ?? held[p.name]?.done}})),
    /** A window closed with nothing done: the card goes with the hub's list again. */
    release: (name: string) => setHeld(held => (held[name]?.done ? held : Object.fromEntries(Object.entries(held).filter(([at]) => at !== name)))),
  };
}

const told = (name: string) => (name === 'coordinator' ? 'The coordinator' : short(name));

/** Under a refusal: where to look next. */
const Next = ({press, href, label}: {press: Press; href: string; label: string}) => (press.state.at === 'failed' ? <Link href={href} hasUnderline>{label}</Link> : null);

function Start({p, token, onClose, onStarted}: {p: Suggestion; token: string; onClose: () => void; onStarted: (done: Done) => void}) {
  const press = usePress(token);
  const [text, setText] = useState(p.text);
  const [known, setKnown] = useState('');
  const start = () =>
    void press.send({do: 'proposal', proposal: p.name, accept: true, text: text.trim(), known: known.trim() || undefined}, reply =>
      onStarted({did: reply.already ? 'already' : 'started', goal: reply.goal, text: reply.text}));
  return (
    <Window title="Start it as a goal" onClose={onClose} foot={<><Failed press={press} again={false} /><Next press={press} href={proposalsAddress(p.project)} label={`See the proposals of ${p.project}`} /><Foot onClose={onClose} press={press} label="Start" isOff={!text.trim()} onPress={start} /></>}>
      <TextArea label="What should be true in the end" value={text} onChange={setText} rows={3} maxLength={MAX_CHARS.text} />
      <TextArea label="How we will know it (you can leave it empty)" value={known} onChange={setKnown} rows={3} maxLength={MAX_CHARS.known} />
      <Text type="supporting" color="secondary" display="block">{`It is a goal of ${p.project} with your yes. The coordinator picks a lead.`}</Text>
    </Window>
  );
}

export function SuggestionCard({p, done, writes, token, now, pane, hold, release}: {p: Suggestion; done?: Done; writes?: boolean; token: string; now: number; pane: string | null; hold: (p: Suggestion, done?: Done) => void; release: (name: string) => void}) {
  const {isMobile} = useAppShellMobile();
  const no = usePress(token);
  const undo = usePress(token);
  const [isStarting, setStarting] = useState(false);
  const size = isMobile ? ('lg' as const) : ('sm' as const);
  const made = done && done.did !== 'declined' ? done : undefined;
  const goal = made?.goal;
  const words = made?.text ?? p.text;
  // Refused as somebody has taken it up: the card says so in place of the button.
  const refused = undo.state.at === 'failed' ? undo.state.error : '';
  const leads = /^(.+) has the goal already: open it to give it up$/.exec(refused)?.[1];
  const held = leads ? `${leads} leads it now` : refused.startsWith('work is under the goal already') ? 'Work is under it now' : undefined;
  const decline = () => {
    hold(p);
    void no.send({do: 'proposal', proposal: p.name, accept: false}, reply => hold(p, {did: 'declined', told: reply.told?.[0]}));
  };
  const unstart = () => void undo.send({do: 'unstart', proposal: p.name}, () => hold(p, {did: 'undone', goal, text: made?.text}));
  return (
    <Card padding={4}>
      <VStack gap={2}>
        <Heading level={3} wordBreak="break-word">
          {goal && done?.did !== 'undone' ? <Link href={goalAddress(goal)} type="inherit" color="primary" hasUnderline>{words}</Link> : words}
        </Heading>
        {!done && (
          <>
            <Dim>
              {pane ? <Link href={pane} type="supporting" hasUnderline>{short(p.by)}</Link> : short(p.by)}
              {', for '}
              <Link href={projectAddress(p.project)} type="supporting" hasUnderline>{p.project}</Link>
              {`, ${spelled(p.at, now)} ago`}
            </Dim>
            {p.gain && <Words><b>Gain </b>{p.gain}</Words>}
            {p.cost && <Words><b>Cost </b>{p.cost}</Words>}
            {writes && (
              <HStack gap={2} wrap="wrap">
                <Button size={size} variant="primary" label="Start it as a goal" isDisabled={no.isOff} onClick={() => { hold(p); setStarting(true); }} />
                <Button size={size} variant="secondary" label="No" isDisabled={no.isOff} onClick={decline} />
              </HStack>
            )}
            <Failed press={no} again={false} />
            <Next press={no} href={proposalsAddress(p.project)} label={`See the proposals of ${p.project}`} />
          </>
        )}
        {done?.did === 'started' &&
          (held ? (
            <Words>{`Started. ${held}, so it cannot be dropped here.`}</Words>
          ) : (
            <>
              <HStack gap={3} vAlign="center" wrap="wrap">
                <Words>Started. The coordinator picks a lead.</Words>
                <Button size={size} variant="secondary" label="Drop the goal" isDisabled={undo.isOff} isLoading={undo.isSending} onClick={unstart} />
              </HStack>
              <Failed press={undo} again={false} lead="Not dropped." />
            </>
          ))}
        {done?.did === 'already' && <Words>Started already. The goal has its own words.</Words>}
        {done?.did === 'undone' && (
          <Words>
            {'Dropped. The proposal is under '}
            <Link href={proposalsAddress(p.project)} hasUnderline>Decided</Link>
            {'.'}
          </Words>
        )}
        {done?.did === 'declined' && (
          <>
            <Words>{`Not started.${done.told ? ` ${told(done.told)} is told.` : ''}`}</Words>
            <Link href={proposalsAddress(p.project)} hasUnderline>{`Decided in ${p.project}`}</Link>
          </>
        )}
      </VStack>
      {isStarting && (
        <Start
          p={p}
          token={token}
          onClose={() => {
            setStarting(false);
            release(p.name);
          }}
          onStarted={done => {
            hold(p, done);
            setStarting(false);
          }}
        />
      )}
    </Card>
  );
}

/** The Inbox's: the newest three, outside its number, and how many more each project has. */
export function Suggested({suggested, writes, token, now}: {suggested: NonNullable<GoalsBoard['suggested']>; writes?: boolean; token: string; now: number}) {
  const {shown, hold, release} = useHeld(suggested.newest);
  const paneOf = usePanes(token, shown.length > 0);
  const more = suggested.more ?? [];
  const count = suggested.newest.length + more.reduce((n, m) => n + m.n, 0);
  if (!count && !shown.length) return null;
  return (
    <VStack gap={2}>
      <HStack gap={2} vAlign="end" wrap="wrap">
        <Heading level={5} accessibilityLevel={2} color="secondary">{count ? `Proposed by agents ${count}` : 'Proposed by agents'}</Heading>
        <Text type="supporting" color="secondary">no hurry</Text>
      </HStack>
      {shown.map(({p, done}) => <SuggestionCard key={p.name} p={p} done={done} writes={writes} token={token} now={now} pane={paneOf(p.by)} hold={hold} release={release} />)}
      {more.length > 0 && (
        <HStack gap={3} wrap="wrap">
          {more.map(m => <Link key={m.project} href={proposalsAddress(m.project)} type="supporting" hasUnderline>{`${m.n} more in ${m.project}`}</Link>)}
        </HStack>
      )}
    </VStack>
  );
}
