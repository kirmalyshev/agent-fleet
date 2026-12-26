// The First steps of an empty board (#1899), at the top of the Inbox until all are done.
import {Card} from '@astryxdesign/core/Card';
import {Heading} from '@astryxdesign/core/Heading';
import {Icon} from '@astryxdesign/core/Icon';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import {VisuallyHidden} from '@astryxdesign/core/VisuallyHidden';
import {Circle, CircleCheck} from 'lucide-react';
import type {Board} from './board.ts';
import {CommandBlock} from './CommandBlock.tsx';
import {firstSteps} from './firstSteps.ts';

// A plain list, not the library's stepper: these steps can be done in any order.
export function FirstSteps({board, hasField}: {board: Board; hasField: boolean}) {
  const steps = firstSteps(board, hasField);
  if (!steps.length) return null;
  return (
    <Card padding={4} data-first-steps="">
      <VStack gap={3}>
        <Heading level={4} accessibilityLevel={2}>First steps</Heading>
        {steps.map(step => (
          <HStack key={step.title} gap={2} vAlign="start">
            <Icon icon={step.done ? CircleCheck : Circle} />
            <StackItem size="fill" style={{minWidth: 0}}>
              <VStack gap={2}>
                <Text color={step.done ? 'secondary' : undefined} display="block">
                  {step.title}
                  <VisuallyHidden>{step.done ? ', done' : ', not done'}</VisuallyHidden>
                </Text>
                {step.hint && <Text type="supporting" color="secondary" display="block">{step.hint}</Text>}
                {step.command && <CommandBlock of={step.command} />}
              </VStack>
            </StackItem>
          </HStack>
        ))}
      </VStack>
    </Card>
  );
}
