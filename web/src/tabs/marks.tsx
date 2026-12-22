// The small marks rows share: a state with its word, findings, and a path cut to `~/`.
import {HStack} from '@astryxdesign/core/Layout';
import {StatusDot} from '@astryxdesign/core/StatusDot';
import {Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import {Tooltip} from '@astryxdesign/core/Tooltip';
import {home, type Flag} from '../fleet.ts';

/** Red is for what a person must act on now (#1239); the fleet handles every other kind itself. */
const FOR_A_PERSON = ['bug', 'rotate'];

const DOTS: Record<string, 'success' | 'warning' | 'neutral'> = {
  working: 'success',
  blocked: 'warning',
  failed: 'warning',
  unknown: 'warning',
  'input-required': 'warning',
};

export function State({state}: {state: string}) {
  return (
    <HStack gap={1.5} vAlign="center">
      <StatusDot variant={DOTS[state] ?? 'neutral'} label={state} />
      <Text type="supporting" color="secondary">{state}</Text>
    </HStack>
  );
}

/** A Token with its detail on hover or focus. */
export function Hint({label, detail, color}: {label: string; detail?: string; color?: 'red' | 'orange' | 'green'}) {
  const token = <Token size="sm" color={color} label={label} description={detail} />;
  return detail ? <Tooltip content={detail}>{token}</Tooltip> : token;
}

export function Flags({flags}: {flags: Flag[]}) {
  return (
    <>
      {flags.map(flag => (
        <Hint key={flag.kind} label={flag.label} detail={flag.detail} color={FOR_A_PERSON.includes(flag.kind) ? 'red' : undefined} />
      ))}
    </>
  );
}

export function Path({path}: {path: string}) {
  const cut = home(path);
  const text = <Text type="code" color="secondary" wordBreak="break-all">{cut}</Text>;
  return cut === path ? text : <Tooltip content={path}>{text}</Tooltip>;
}
