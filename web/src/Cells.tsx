import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {HStack} from '@astryxdesign/core/Layout';
import {StatusDot} from '@astryxdesign/core/StatusDot';
import {Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import {Tooltip} from '@astryxdesign/core/Tooltip';
import {StateMark} from './StateMark.tsx';

// No state is red here: red is for what is broken now and needs a person.
const TONES: Record<string, 'success' | 'warning'> = {working: 'success', blocked: 'warning', unknown: 'warning', failed: 'warning', 'input-required': 'warning'};

export function State({state}: {state: string}) {
  // Working is amber on a phone (#1504).
  const isAmber = useAppShellMobile().isMobile && state === 'working';
  return (
    <HStack gap={1} vAlign="center">
      {isAmber ? <StateMark state="working" label={state} /> : <StatusDot variant={TONES[state] ?? 'neutral'} label={state} />}
      <Text>{state}</Text>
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
