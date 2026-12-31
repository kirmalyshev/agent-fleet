// A goal's stages on its page (#3035): a pause, the lead's round of questions, and the summary
// that waits for the person's yes. The hub holds the state; this page sends presses.
import {useRef, useState} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Heading, Text} from '@astryxdesign/core/Text';
import {TextArea} from '@astryxdesign/core/TextArea';
import {Token} from '@astryxdesign/core/Token';
import type {Course, GoalPage, Question, Round, RoundAnswer, Summary} from '../goals.ts';
import {short} from '../goalsView.ts';
import type {PressBody} from '../goalsPress.ts';
import {load, save} from '../storage.ts';
import {Failed, usePress, type Press} from './GoalActs.tsx';
import {Dim, Words} from './goalParts.tsx';

/** The waits the hub stands up for a round and a summary: this block says them, so no list of the goal's page does too. */
export const isStageWait = (what: string) => what.startsWith('Questions on the board: round ') || what === 'The summary on the board waits for your yes';

const PARTS: [keyof Summary, string][] = [
  ['means', 'What it means'],
  ['reached_when', 'How we know it is reached'],
  ['form', 'The form of the solution'],
  ['not_wanted', 'What is not wanted'],
  ['risks', 'Open risks'],
];

/** Words typed and not sent stay in this browser. */
function useDraft(key: string) {
  const [draft, setDraft] = useState(() => load(key) ?? '');
  const put = (next: string) => {
    save(key, next || null);
    setDraft(next);
  };
  return [draft, put] as const;
}

/** What a question's fields hold. */
type Draft = {picked: string[]; words: string};

const answerOf = (q: number, {picked, words}: Draft): RoundAnswer => ({q, ...(picked.length && {picked}), ...(words.trim() && {words: words.trim()})});

const said = (a: RoundAnswer, q: Question) =>
  a.as_recommended ? q.recommended.join(', ') : [a.picked?.join(', '), a.words].filter(Boolean).join(' · ');

function Asked({round, q, press, onSend, onTouched}: {round: Round; q: Question; press: Press; /** `taken`: called once the hub has the answer. */ onSend: (answer: RoundAnswer, taken: () => void) => void; onTouched: (q: number, draft: Draft) => void}) {
  const {isMobile} = useAppShellMobile();
  const size = isMobile ? 'lg' : 'md';
  const given = round.answers?.find(a => a.answer.q === q.q);
  const [isChanging, setChanging] = useState(false);
  const [picked, setPicked] = useState<string[]>([]);
  const [words, setWords] = useDraft(`round:${round.id}:${q.q}`);
  const touch = (nextPicked: string[], nextWords: string) => {
    setPicked(nextPicked);
    setWords(nextWords);
    onTouched(q.q, {picked: nextPicked, words: nextWords});
  };
  // Cleared once the hub has it: a refusal or a cut line leaves what was ticked and typed.
  const send = () =>
    onSend(answerOf(q.q, {picked, words}), () => {
      setChanging(false);
      touch([], '');
    });
  return (
    <div data-question={q.q}><Card>
      <VStack gap={2}>
        <Heading level={3} wordBreak="break-word">{`${q.q}. ${q.title}`}</Heading>
        <Words><Text>{q.text}</Text></Words>
        {given && !isChanging ? (
          <VStack gap={2}>
            <div style={{borderInlineStart: '3px solid var(--color-text-green)', paddingInlineStart: 'var(--spacing-3)'}}>
              <Dim>{given.via === 'pane' ? 'Your answer, said in the pane' : 'Your answer'}</Dim>
              <Text display="block" weight="semibold" wordBreak="break-word">{said(given.answer, q)}</Text>
            </div>
            <HStack><Button size={size} variant="secondary" label="Change" onClick={() => setChanging(true)} /></HStack>
          </VStack>
        ) : (
          <VStack gap={2}>
            {q.facts && <Dim>{`Looked up: ${q.facts}`}</Dim>}
            {!q.options?.length && <Dim>{`Recommended: ${q.recommended.join(', ')}`}</Dim>}
            {q.options?.map(option => {
              const isPicked = picked.includes(option);
              return (
                <Button
                  key={option}
                  aria-label={q.recommended.includes(option) ? `${option} (recommended)` : option}
                  size={size}
                  variant={isPicked ? 'primary' : 'secondary'}
                  aria-pressed={isPicked}
                  label={q.recommended.includes(option) ? `${option} (recommended)` : option}
                  // A long option takes the lines it needs: a cut one cannot be chosen knowingly.
                  style={{height: 'auto', minHeight: isMobile ? 44 : 36, paddingBlock: 'var(--spacing-2)', whiteSpace: 'normal', justifyContent: 'flex-start', textAlign: 'start'}}
                  endContent={q.recommended.includes(option) && <Token size="sm" color="green" label="Recommended" />}
                  isDisabled={press.isOff}
                  onClick={() => touch(isPicked ? picked.filter(p => p !== option) : q.several ? [...picked, option] : [option], words)}
                >
                  <span style={{display: 'block', width: '100%', whiteSpace: 'normal', textAlign: 'start'}}>{option}</span>
                </Button>
              );
            })}
            {q.several && <Dim>Pick as many as you like.</Dim>}
            <TextArea label="Or answer in your own words" value={words} onChange={next => touch(picked, next)} rows={2} />
            <HStack gap={2}>
              <Button size={size} variant="primary" label="Send" aria-label={`Send answer ${q.q}`} isDisabled={press.isOff || (!picked.length && !words.trim())} onClick={send} />
            </HStack>
          </VStack>
        )}
      </VStack>
    </Card></div>
  );
}

function Questions({goal, round, token}: {goal: GoalPage; round: Round; token: string}) {
  const {isMobile} = useAppShellMobile();
  const press = usePress(token, JSON.stringify(round.answers ?? []));
  const [touched, setTouched] = useState<ReadonlySet<number>>(
    () => new Set(round.questions.filter(q => load(`round:${round.id}:${q.q}`)).map(q => q.q)),
  );
  const via = isMobile ? 'phone' : 'board';
  const drafts = useRef(new Map<number, Draft>());
  // “Try again” sends what the fields hold now, not what they held at the first press.
  const now = (body: PressBody): PressBody | undefined => {
    if (body.do !== 'round') return body;
    const answers = body.answers.flatMap(a => {
      const draft = drafts.current.get(a.q);
      if (!draft) return [a];
      const isTouched = draft.picked.length || draft.words.trim();
      // Touched since "All as recommended": it waits for its own Send, as at the first press.
      if (a.as_recommended) return isTouched ? [] : [a];
      return isTouched ? [answerOf(a.q, draft)] : [];
    });
    if (JSON.stringify(answers) === JSON.stringify(body.answers)) return body;
    return answers.length ? {...body, answers} : undefined;
  };
  const send = (answers: RoundAnswer[], taken?: () => void) => void press.send({do: 'round', goal: goal.id, round: round.id, answers, via}, taken);
  // Only what nobody has touched: what is ticked or typed and not sent stays.
  const open = round.questions.filter(q => !touched.has(q.q) && !round.answers?.some(a => a.answer.q === q.q));
  const waiting = round.questions.filter(q => touched.has(q.q)).length;
  const all = !!open.length && (
    <HStack gap={3} vAlign="center" wrap="wrap">
      <Button size={isMobile ? 'lg' : 'md'} variant="primary" label="All as recommended" isDisabled={press.isOff} onClick={() => send(open.map(q => ({q: q.q, as_recommended: true})))} />
      <Dim>{`Answers the ${open.length === 1 ? 'open question' : `${open.length} open questions`}.${waiting ? ' What you have not sent stays.' : ''}`}</Dim>
    </HStack>
  );
  const done = round.answers?.length ?? 0;
  return (
    <VStack gap={3}>
      <Heading level={2} wordBreak="break-word">{`${goal.lead ? short(goal.lead.agent) : 'The lead'} asks you`}</Heading>
      <Dim>{`Round ${round.number} · ${done} of ${round.questions.length} answered. Nothing starts before your yes.`}</Dim>
      {all}
      <Failed press={press} now={now} />
      {round.questions.map(q => (
        <Asked key={q.q} round={round} q={q} press={press} onSend={(a, taken) => send([a], taken)} onTouched={(n, draft) => {
          drafts.current.set(n, draft);
          setTouched(was => {
            const next = new Set(was);
            if (draft.picked.length || draft.words.trim()) next.add(n);
            else next.delete(n);
            return next;
          });
        }} />
      ))}
      {all}
    </VStack>
  );
}

/** A paused goal takes no answer and no yes: only its end is offered. Drawn anew at each pause. */
function Paused({goal, course, token}: {goal: GoalPage; course: Extract<Course, {state: 'paused'}>; token: string}) {
  const {isMobile} = useAppShellMobile();
  const press = usePress(token);
  return (
    <Card>
      <VStack gap={2}>
        <Heading level={2} wordBreak="break-word">{`Paused by ${course.by.startsWith('human:') ? 'you' : course.by === 'coordinator' ? 'the coordinator' : short(course.by)}: ${course.why}`}</Heading>
        <Words><Text>{`Ends: ${course.ends}`}</Text></Words>
        <Dim>New work stops. What runs goes on.</Dim>
        <Failed press={press} />
        <HStack>
          <Button size={isMobile ? 'lg' : 'md'} variant="primary" label="Resume" isDisabled={press.isOff} onClick={() => void press.send({do: 'stages', goal: goal.id, act: 'resume'})} />
        </HStack>
      </VStack>
    </Card>
  );
}

function SummedUp({goal, summary, token}: {goal: GoalPage; summary: Summary; token: string}) {
  const {isMobile} = useAppShellMobile();
  const size = isMobile ? 'lg' : 'md';
  const press = usePress(token);
  const [isNot, setNot] = useState(false);
  const [words, setWords] = useDraft(`not-yet:${summary.id}`);
  return (
    <VStack gap={3}>
      <Heading level={2}>What your lead understood</Heading>
      <Card>
        <VStack gap={3}>
          {PARTS.map(([key, title]) => (
            <div key={key}>
              <Text display="block" weight="semibold">{title}</Text>
              <Words><Text>{summary[key]}</Text></Words>
            </div>
          ))}
        </VStack>
      </Card>
      <Dim>Nothing starts before your yes.</Dim>
      <Failed press={press} typed={words.trim()} resend={body => void press.send(body, () => setWords(''))} />
      {isNot ? (
        <VStack gap={2}>
          <TextArea label="What is not right yet?" value={words} onChange={setWords} rows={3} />
          <HStack gap={2}>
            <Button size={size} variant="primary" label="Send my words" aria-label="Send my words on the summary" isDisabled={press.isOff || !words.trim()} onClick={() => void press.send({do: 'not-understood', goal: goal.id, summary: summary.id, words: words.trim(), via: isMobile ? 'phone' : 'board'}, () => setWords(''))} />
            <Button size={size} variant="secondary" label="Back" onClick={() => setNot(false)} />
          </HStack>
        </VStack>
      ) : (
        <HStack gap={2}>
          <Button size={size} variant="primary" label="Yes, that is it" isDisabled={press.isOff} onClick={() => void press.send({do: 'understood', goal: goal.id, summary: summary.id})} />
          <Button size={size} variant="secondary" label="Not yet" onClick={() => setNot(true)} />
        </HStack>
      )}
    </VStack>
  );
}

/** Whether the block asks the person something: the top card would only point at it. */
export const stagesAsk = ({course, phase}: GoalPage) =>
  phase === 'open' && course?.state === 'active' && ((course.at.stage === 'interview' && !!course.at.round) || course.at.stage === 'summary');

export function GoalStages({goal, token}: {goal: GoalPage; token: string}) {
  const course = goal.course;
  if (!course) return null;
  if (course.state === 'paused') return <Paused key={course.since ?? `${course.by}: ${course.why}`} goal={goal} course={course} token={token} />;
  const {at} = course;
  if (at.stage === 'interview' && at.round) return <Questions key={at.round.id} goal={goal} round={at.round} token={token} />;
  if (at.stage === 'summary') return <SummedUp key={at.id} goal={goal} summary={at} token={token} />;
  // Locked, with nothing of the person's to do yet: said, so a goal where nothing starts is no riddle.
  if (at.stage === 'placed' || at.stage === 'interview') {
    const who = goal.lead ? short(goal.lead.agent) : 'its lead';
    return <Dim>{`Nothing new starts before your yes. Next: ${who} asks you its questions, or writes down what it understood.`}</Dim>;
  }
  return null;
}
