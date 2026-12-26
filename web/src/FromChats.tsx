// What was handed in from a chat, and the questions a chat answered (#2192).
import {useState} from 'react';
import {Button} from '@astryxdesign/core/Button';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {IconButton} from '@astryxdesign/core/IconButton';
import {Icon} from '@astryxdesign/core/Icon';
import {StatusDot} from '@astryxdesign/core/StatusDot';
import {Heading, Text} from '@astryxdesign/core/Text';
import {X} from 'lucide-react';
import {age, type ChatAnswer, type ChatTask, type Chats} from './board.ts';
import {startedTree} from './started.ts';

const SAYS: Record<ChatTask['outcome'], [string, string]> = {
  unlinked: ['Not started', 'gray'],
  working: ['Working', 'blue'],
  done: ['Done, report to come', 'green'],
  failed: ['Failed', 'red'],
  answered: ['Report', 'green'],
};

function Row({task, skew, onClear}: {task: ChatTask; skew: number; onClear?: (id: string) => void}) {
  const [isWhole, setWhole] = useState(false);
  const [word, hue] = SAYS[task.outcome];
  return (
    <VStack gap={1} data-chat-task={task.id}>
      <HStack gap={2} vAlign="center">
        <StatusDot variant="neutral" label={word} style={{backgroundColor: `var(--color-icon-${hue})`, flexShrink: 0}} />
        <StackItem size="fill" style={{minWidth: 0}}>
          <Text display="block" maxLines={1} hasTruncateTooltip={false}>
            {task.words}
          </Text>
        </StackItem>
        <Text type="supporting" color="secondary" textWrap="nowrap">
          {`${word} · ${age(Date.now() + skew - Date.parse(task.since))} ago`}
        </Text>
        {onClear && <IconButton label={`Clear from the list: ${task.words}`} size="sm" variant="ghost" icon={<Icon icon={X} />} onClick={() => onClear(task.id)} />}
      </HStack>
      <Text type="supporting" color="secondary" display="block">
        {task.repo}
      </Text>
      {task.report && (
        <VStack gap={1} hAlign="start">
          <Text type="supporting" display="block" wordBreak="break-word" maxLines={isWhole ? undefined : 2} hasTruncateTooltip={false} style={isWhole ? {whiteSpace: 'pre-wrap'} : undefined}>
            {task.report}
          </Text>
          <Button label={isWhole ? 'Close the report' : 'Whole report'} size="sm" variant="ghost" onClick={() => setWhole(!isWhole)} />
        </VStack>
      )}
      {startedTree(task.agents).map(({agent, depth}) => (
        <Text key={agent.id} type="supporting" color="secondary" display="block" style={{paddingInlineStart: 16 + depth * 16}}>
          {`${agent.id.split('/').pop()} · ${[agent.host, agent.state ?? 'gone'].filter(Boolean).join(' · ')}`}
        </Text>
      ))}
    </VStack>
  );
}

function Answered({answer, skew, onNotMe}: {answer: ChatAnswer; skew: number; onNotMe?: (ask: string) => void}) {
  return (
    <VStack gap={1} hAlign="start" data-chat-answer={answer.ask}>
      <Text display="block" wordBreak="break-word">
        {answer.question}
      </Text>
      <Text type="supporting" display="block" wordBreak="break-word">
        {answer.answer}
      </Text>
      <Text type="supporting" color="secondary" display="block">
        {`Answered from the chat ${answer.chat} · ${age(Date.now() + skew - Date.parse(answer.at))} ago`}
      </Text>
      {answer.again ? (
        <Text type="supporting" color="secondary" display="block">
          Asked again: it is open in the Inbox.
        </Text>
      ) : (
        <Button label="This was not me" size="sm" variant="secondary" onClick={() => onNotMe?.(answer.ask)} />
      )}
    </VStack>
  );
}

export function FromChats({chats, skew, onClear, onNotMe}: {chats: Chats; skew: number; onClear?: (id: string) => void; onNotMe?: (ask: string) => void}) {
  if (!chats.tasks.length && !chats.answered.length) return null;
  return (
    <VStack gap={3} data-from-chats="">
      <Heading level={5} accessibilityLevel={2} color="secondary">
        From chats
      </Heading>
      {chats.answered.map(a => (
        <Answered key={a.ask} answer={a} skew={skew} onNotMe={onNotMe} />
      ))}
      {chats.tasks.map(t => (
        <Row key={t.id} task={t} skew={skew} onClear={onClear} />
      ))}
      {chats.more > 0 && (
        <Text type="supporting" color="secondary" display="block">
          {`${chats.more} more`}
        </Text>
      )}
    </VStack>
  );
}
