// One task (#3251): what it is, who has it, what was asked about it with the answers, and a field
// to write about it. Every task opens here, also one with no web address.
import {useEffect} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Card} from '@astryxdesign/core/Card';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {List, ListItem} from '@astryxdesign/core/List';
import {Skeleton} from '@astryxdesign/core/Skeleton';
import {Heading, Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import {AgentLink} from '../agentLink.tsx';
import {SentFiles} from '../Attach.tsx';
import {plain} from '../attach.ts';
import {age, type Board} from '../board.ts';
import {State} from '../Cells.tsx';
import {ExtLink} from '../ExtLink.tsx';
import {ForGoal} from '../ForGoal.tsx';
import {ago, short} from '../goalsView.ts';
import {refLabel, webUrl} from '../inbox.ts';
import type {KTask} from '../kanban.ts';
import {SayTo, useTalk} from '../SayTo.tsx';
import {talkPath, type Asked} from '../say.ts';
import {tabAddress} from '../taskView.ts';
import {askError, askStatus, isSettled} from '../useAsked.ts';
import {taskReads, waitWords} from '../waits.ts';
import {Crumb, Dim, Section, TALL, Words} from './goalParts.tsx';
import {Gone} from './marks.tsx';
import {OlderWait, useOlder} from '../older.tsx';

/** One question, with its answer or where to give it. */
function Question({of, now}: {of: Asked; now: number}) {
  const answered = of.answer !== undefined;
  return (
    <ListItem
      align="first-line"
      label={<Words>{of.question}</Words>}
      description={
        <VStack gap={0.5}>
          {answered && (
            <>
              <SentFiles text={of.answer!} />
              <Words><Text weight="semibold">{`${of.answeredBy ? short(of.answeredBy) : 'You'}: `}</Text>{plain(of.answer!)}</Words>
            </>
          )}
          <Dim>{[`${short(of.by)} asked${of.since ? ` ${ago(of.since, now)}` : ''}`, answered && of.at && `answered ${ago(of.at, now)}`].filter(Boolean).join(' · ')}</Dim>
          {!answered && (of.you ? <Link href={`#inbox/${encodeURIComponent(of.id)}`} hasUnderline>Answer it in the Inbox</Link> : <Dim>Not answered yet. Its lead answers this one.</Dim>)}
        </VStack>
      }
      endContent={answered ? undefined : <Token size="sm" color={of.you ? 'orange' : 'default'} label={of.you ? 'Waits for you' : 'Open'} />}
    />
  );
}

const Fact = ({name, children}: {name: string; children: React.ReactNode}) => (
  <HStack gap={3} vAlign="start">
    <StackItem style={{flex: '0 0 72px'}}><Text type="supporting" color="secondary">{name}</Text></StackItem>
    <StackItem size="fill" style={{minWidth: 0}}>{children}</StackItem>
  </HStack>
);

function Person({agent, board}: {agent: string; board: Board}) {
  const {state} = (board.state.agents[agent] as {state?: string} | undefined) ?? {};
  return (
    <Text display="block" wordBreak="break-word">
      <AgentLink agent={agent} />
      <Text type="supporting" color="secondary">{` · ${agent in board.state.agents ? (state ?? 'up') : 'not up'}`}</Text>
    </Text>
  );
}

export function TaskPage({id, board, token, skew}: {id: string; board: Board; token: string; skew: number}) {
  const {isMobile} = useAppShellMobile();
  const task = board.state.tasks[id] as KTask | undefined;
  const about = {task: id};
  const canSay = !!board.given?.says;
  const talk = useTalk(about, token, canSay && !!task);
  useEffect(() => void document.querySelector('[data-task]')?.scrollIntoView(), [id]);
  const older = useOlder(!task);
  const now = Date.now() + skew;
  // A phone's corner buttons lie over the end of that line: there the id stands under the title.
  const crumb = <Crumb root={{label: 'Tasks', href: `#${tabAddress('tasks')}`}} project={isMobile ? undefined : id.replace(/^task:/, '')} />;
  // Not said to be gone before the older finished ones are here.
  if (!task) return <VStack gap={6}>{crumb}{older.isHere ? <Gone says="This task is not on the board any more." /> : <OlderWait older={older} />}</VStack>;
  const {owner, last_owner: last} = task.phase as {owner?: string; last_owner?: string};
  const has = owner ?? task.owner ?? undefined;
  const {state, wait} = taskReads(id, task, board.waits);
  const blockers = Object.values(board.state.blockers ?? {}).filter(b => b.task === id);
  const failed = talk ? undefined : askError(talkPath(about), token) ?? (askStatus(talkPath(about), token) ? 'The hub does not say what was asked about it.' : undefined);
  return (
    <VStack gap={6} data-task={id} style={{maxWidth: 820}}>
      {crumb}
      <VStack gap={3}>
        <Heading level={1} wordBreak="break-word">{task.title || id.replace(/^task:/, '')}</Heading>
        {isMobile && !(webUrl(task.url) && refLabel(task.url!) === id.replace(/^task:/, '')) && <Text type="code" color="secondary" wordBreak="break-word">{id.replace(/^task:/, '')}</Text>}
        {/* Kanban and Tasks led straight to it before: here it stands by the title. */}
        {webUrl(task.url) && <Text display="block" wordBreak="break-word"><ExtLink href={task.url!} tooltip={task.url!} style={isMobile ? TALL : undefined}>{`Open ${refLabel(task.url!)}`}</ExtLink></Text>}
        <ForGoal task={task} board={board} />
        <Card padding={isMobile ? 3 : 4}>
          <VStack gap={2}>
            <Fact name="State">
              <HStack gap={2} vAlign="center"><State state={state || 'unknown'} /><Text type="supporting" color="secondary">{`for ${age(now - Date.parse(task.since))}`}</Text></HStack>
              {wait && <Text type="supporting" display="block" wordBreak="break-word">{waitWords(wait, now)}</Text>}
            </Fact>
            <Fact name="Owner">{has ? <Person agent={has} board={board} /> : <Text color="secondary">{last ? `nobody now; ${short(last)} had it` : 'nobody'}</Text>}</Fact>
            {task.lead && task.lead !== has && <Fact name="Lead"><Person agent={task.lead} board={board} /></Fact>}
            {blockers.length > 0 && <Fact name="Blocked by">{blockers.map(b => <Words key={b.what}>{b.what}</Words>)}</Fact>}
          </VStack>
        </Card>
      </VStack>
      {canSay ? (
        <>
          <Section title="Questions and answers">
            {failed ? <Dim>{failed}</Dim> : !talk ? (isSettled(talkPath(about), token) ? <Dim>The hub did not answer. The page asks again.</Dim> : <Skeleton width="100%" height={56} />) : talk.questions.length ? (
              <Card padding={0}><List hasDividers density="balanced">{talk.questions.map(q => <Question key={q.id} of={q} now={now} />)}</List></Card>
            ) : (
              !talk.missing && <Dim>Nobody has asked anything about this task.</Dim>
            )}
            {talk?.missing && <Dim>{`Older questions are missing: ${talk.missing}.`}</Dim>}
          </Section>
          <Section title="Write about this task">
            <SayTo about={about} token={token} skew={skew} label="A question, a change, or what to do next" />
          </Section>
        </>
      ) : (
        <Dim>This hub does not take words about a task yet: update it to write here.</Dim>
      )}
    </VStack>
  );
}
