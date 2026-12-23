// The small marks rows share: a state with its word, findings, a path cut to `~/`,
// a link out and a long text folded.
import {useLayoutEffect, useRef, useState, type ComponentProps, type KeyboardEvent} from 'react';
import {Link} from '@astryxdesign/core/Link';
import {HStack} from '@astryxdesign/core/Layout';
import {StatusDot} from '@astryxdesign/core/StatusDot';
import {Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import {Tooltip} from '@astryxdesign/core/Tooltip';
import {findingPlain, home} from '../findings.ts';
import type {Flag} from '../fleet.ts';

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
        <Hint key={flag.kind} label={flag.label} detail={flag.detail} color={findingPlain(flag.kind).you ? 'red' : undefined} />
      ))}
    </>
  );
}

export function Path({path}: {path: string}) {
  const cut = home(path);
  const text = <Text type="code" color="secondary" wordBreak="break-all">{cut}</Text>;
  return cut === path ? text : <Tooltip content={path}>{text}</Tooltip>;
}

/** A long link or word breaks wherever it has to. */
export const ANYWHERE = {overflowWrap: 'anywhere'} as const;

/** A link that leaves the board: it wraps, and the new-tab mark stays beside its end. */
export const Out = (props: ComponentProps<typeof Link>) => <Link isExternalLink style={{display: 'inline', ...ANYWHERE}} {...props} />;

/** A text folded after three lines; a tap or Enter opens it. A short one is just text. */
export function Fold({children, type, color}: {children: string; type?: 'supporting'; color?: 'secondary'}) {
  const [isOpen, setOpen] = useState(false);
  const [isCut, setCut] = useState(false);
  const ref = useRef<HTMLSpanElement>(null);
  useLayoutEffect(() => {
    const node = ref.current;
    if (!node || isOpen) return;
    const measure = () => setCut(node.scrollHeight > node.clientHeight + 1);
    measure();
    const watch = new ResizeObserver(measure);
    watch.observe(node);
    return () => watch.disconnect();
  }, [children, isOpen]);
  const toggle = () => setOpen(!isOpen);
  const press = (event: KeyboardEvent) => {
    if (event.key !== 'Enter' && event.key !== ' ') return;
    event.preventDefault();
    toggle();
  };
  const opens = isCut || isOpen ? {role: 'button', tabIndex: 0, 'aria-expanded': isOpen, onClick: toggle, onKeyDown: press} : {};
  return (
    <Text ref={ref} type={type} color={color} display="block" maxLines={isOpen ? 0 : 3} hasTruncateTooltip={false} style={ANYWHERE} {...opens}>
      {children}
    </Text>
  );
}
