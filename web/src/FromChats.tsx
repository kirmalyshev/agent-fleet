// The questions a chat answered (#2192), rows under "Answered".
import {useState} from 'react';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {StatusDot} from '@astryxdesign/core/StatusDot';
import {Text} from '@astryxdesign/core/Text';
import {type ChatAnswer} from './board.ts';

/** A question a chat answered, a row under "Answered". */
export function ChatAnswered({answer, onNotMe}: {answer: ChatAnswer; onNotMe: (ask: string) => Promise<void>}) {
  // Until the board says so: `true` while on its way, a string for why it did not arrive.
  const [pressed, setPressed] = useState<boolean | string>(false);
  const notMe = () => {
    setPressed(true);
    onNotMe(answer.ask).catch((error: Error) => setPressed(error.message));
  };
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
            {typeof pressed === 'string' && !answer.again && (
              <Text type="supporting" wordBreak="break-word" role="alert">
                Not taken back: {pressed}
              </Text>
            )}
          </VStack>
        </StackItem>
        {!answer.again && (
          <StackItem style={{flexShrink: 0}}>
            <Button label="This was not me" size="sm" variant="ghost" isDisabled={pressed === true} onClick={notMe} />
          </StackItem>
        )}
      </HStack>
    </Card>
  );
}
