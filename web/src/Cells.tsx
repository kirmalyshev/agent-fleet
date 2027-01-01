import {stateWord} from './taskView.ts';
import {HStack} from '@astryxdesign/core/Layout';
import {StatusDot} from '@astryxdesign/core/StatusDot';
import {Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import {Tooltip} from '@astryxdesign/core/Tooltip';

// No state is red here: red is for what is broken now and needs a person.
const TONES: Record<string, 'success' | 'warning'> = {working: 'success', waits: 'warning', blocked: 'warning', unknown: 'warning', failed: 'warning', 'input-required': 'warning'};

/** A task's state, or a gate's; an agent's is `AgentState`. */
export function State({state}: {state: string}) {
  return (
    <HStack gap={1} vAlign="center">
      <StatusDot variant={TONES[state] ?? 'neutral'} label={stateWord(state)} />
      <Text>{stateWord(state)}</Text>
    </HStack>
  );
}

export function Tag({label, detail, color = 'default'}: {label: string; detail?: string; color?: 'default' | 'red' | 'yellow' | 'green'}) {
  const token = <Token label={label} color={color} size="sm" />;
  return detail ? <Tooltip content={detail}>{token}</Tooltip> : token;
}

/** A cell's text: an id or a name wraps, never cut off. */
export function Cell({children, isCode}: {children: string; isCode?: boolean}) {
  return (
    <Text type={isCode ? 'code' : undefined} display="block" wordBreak="break-word">
      {children}
    </Text>
  );
}
