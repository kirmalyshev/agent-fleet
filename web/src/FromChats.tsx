// What was handed in from a chat, and the questions a chat answered (#2192).
import {useLayoutEffect, useRef, useState} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {IconButton} from '@astryxdesign/core/IconButton';
import {Icon} from '@astryxdesign/core/Icon';
import {StatusDot} from '@astryxdesign/core/StatusDot';
import {Heading, Text} from '@astryxdesign/core/Text';
import {X} from 'lucide-react';
import {age, type ChatAnswer, type ChatTask} from './board.ts';
import {startedTree, taskSays} from './started.ts';

const SHOWN = 3;

/** The report, two lines of it until opened; the button only where something is cut. */
function Report({text}: {text: string}) {
  const box = useRef<HTMLDivElement>(null);
  const [isWhole, setWhole] = useState(false);
  const [isCut, setCut] = useState(false);
  useLayoutEffect(() => {
    const line = box.current?.firstElementChild;
    if (line && !isWhole) setCut(line.scrollHeight > line.clientHeight + 1);
  });
  return (
    <VStack gap={1} hAlign="start">
      <div ref={box} style={{alignSelf: 'stretch'}}>
        <Text type="supporting" display="block" wordBreak="break-word" maxLines={isWhole ? undefined : 2} hasTruncateTooltip={false} style={isWhole ? {whiteSpace: 'pre-wrap'} : undefined}>
          {text}
        </Text>
      </div>
      {isCut && <Button label={isWhole ? 'Close the report' : 'Whole report'} size="sm" variant="ghost" style={{marginInlineStart: 'calc(-1 * var(--spacing-3))'}} onClick={() => setWhole(!isWhole)} />}
    </VStack>
  );
}

function Row({task, skew, onClear}: {task: ChatTask; skew: number; onClear: (id: string) => void}) {
  const {isMobile} = useAppShellMobile();
  const says = taskSays(task.outcome === 'answered' ? {state: task.state, outcome: 'done'} : task);
  const came = (
    <Text type="supporting" color="secondary" textWrap="nowrap" display="block">
      {`${says.word} · ${age(Date.now() + skew - Date.parse(task.since))} ago`}
    </Text>
  );
  return (
    <HStack gap={2} vAlign="start" data-chat-task={task.id}>
      {/* A column of its own, so everything of the task starts under its words. */}
      <div style={{height: '1lh', display: 'flex', alignItems: 'center'}}>
        <StatusDot variant="neutral" label={says.word} style={{backgroundColor: `var(--color-icon-${says.hue})`, flexShrink: 0}} />
      </div>
      <StackItem size="fill" style={{minWidth: 0}}>
        <VStack gap={1}>
          <Text display="block" maxLines={1} hasTruncateTooltip={false}>
            {task.words}
          </Text>
          {isMobile && came}
          <Text type="supporting" color="secondary" display="block">
            {task.repo}
          </Text>
          {task.report && <Report text={task.report} />}
          {startedTree(task.agents).map(({agent, depth}) => (
            <Text key={agent.id} type="supporting" color="secondary" display="block" style={{paddingInlineStart: depth * 16}}>
              {`${agent.id.split('/').pop()} · ${[agent.host, agent.state ?? 'gone'].filter(Boolean).join(' · ')}`}
            </Text>
          ))}
        </VStack>
      </StackItem>
      {!isMobile && came}
      <IconButton label={`Clear from the list, the task goes on: ${task.words}`} tooltip="Clear from the list; the task goes on" size="sm" variant="ghost" icon={<Icon icon={X} />} onClick={() => onClear(task.id)} />
    </HStack>
  );
}

export function FromChats({tasks, skew, onClear}: {tasks: ChatTask[]; skew: number; onClear: (id: string) => void}) {
  const [isAll, setAll] = useState(false);
  if (!tasks.length) return null;
  const shown = isAll ? tasks : tasks.slice(0, SHOWN);
  return (
    <VStack gap={3} data-from-chats="">
      <Heading level={4} accessibilityLevel={2} color="secondary">
        From chats
      </Heading>
      {shown.map(t => (
        <Row key={t.id} task={t} skew={skew} onClear={onClear} />
      ))}
      {tasks.length > SHOWN && (
        <HStack>
          <Button label={isAll ? 'Show fewer' : `${tasks.length - SHOWN} more`} size="sm" variant="ghost" onClick={() => setAll(!isAll)} />
        </HStack>
      )}
    </VStack>
  );
}

/** A question a chat answered, a row under "Answered". */
export function ChatAnswered({answer, onNotMe}: {answer: ChatAnswer; onNotMe: (ask: string) => void}) {
  return (
    <Card padding={3} data-chat-answer={answer.ask}>
      <HStack gap={3} vAlign="center">
        <StatusDot variant="success" label="Answered" />
        <StackItem size="fill" style={{minWidth: 0}}>
          <VStack gap={0.5}>
            <Text display="block" wordBreak="break-word">
              {answer.question}
            </Text>
            <Text type="supporting" color="secondary" wordBreak="break-word">
              <span title={`chat ${answer.chat}`}>{`Answered from a chat: ${answer.answer}${/[.?!…]$/.test(answer.answer) ? '' : '.'}${answer.again ? ' Asked again.' : ''}`}</span>
            </Text>
          </VStack>
        </StackItem>
        {!answer.again && (
          <StackItem style={{flexShrink: 0}}>
            <Button label="This was not me" size="sm" variant="ghost" onClick={() => onNotMe(answer.ask)} />
          </StackItem>
        )}
      </HStack>
    </Card>
  );
}
