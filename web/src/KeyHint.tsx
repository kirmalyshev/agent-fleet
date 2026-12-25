// The small keys beside a thing they do, drawn from the table (`keys.ts`). A phone shows none.
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {HStack} from '@astryxdesign/core/Layout';
import {Tooltip} from '@astryxdesign/core/Tooltip';
import type {CSSProperties, ReactNode} from 'react';
import type {Key} from './keys.ts';

const isMac = /Mac|iPhone|iPad/.test(navigator.platform);
/** What a key is painted as, and what it is called: a glyph says nothing to a screen reader. */
const CAPS: Record<string, [string, string]> = {
  mod: isMac ? ['⌘', 'Command'] : ['Ctrl', 'Control'],
  ctrl: ['Ctrl', 'Control'],
  shift: ['Shift', 'Shift'],
  enter: ['↵', 'Enter'],
  escape: ['Esc', 'Escape'],
  up: ['↑', 'Up'],
  down: ['↓', 'Down'],
  alt: isMac ? ['⌥', 'Option'] : ['Alt', 'Alt'],
  backquote: ['`', 'Backquote'],
};
const capOf = (key: string): [string, string] => CAPS[key] ?? [key.toUpperCase(), key.toUpperCase()];

/** Small and quiet. It takes its colour from the words around it, so it reads on any surface. */
const CAP: CSSProperties = {
  display: 'inline-flex',
  alignItems: 'center',
  justifyContent: 'center',
  boxSizing: 'border-box',
  minWidth: 22,
  height: 20,
  paddingInline: 3,
  borderRadius: 'var(--radius-inner)',
  border: '1px solid color-mix(in srgb, currentColor 22%, transparent)',
  background: 'color-mix(in srgb, currentColor 6%, transparent)',
  fontFamily: 'var(--font-family-body)',
  fontSize: 11,
  lineHeight: 1,
};

/** One press: `mod+k` is two caps. */
export function Caps({keys}: {keys: string}) {
  const caps = keys.split('+').map(capOf);
  return (
    <span role="img" aria-label={caps.map(([, name]) => name).join(' + ')} style={{display: 'inline-flex', gap: 3}}>
      {caps.map(([painted], i) => (
        <kbd key={i} aria-hidden="true" style={CAP}>
          {painted}
        </kbd>
      ))}
    </span>
  );
}

/** `G` then `I`, or `1` to `9`. */
export function Keys({of: {press, or, to}}: {of: Pick<Key, 'press' | 'or' | 'to'>}) {
  const word = (said: string) => <span style={{fontSize: 11, opacity: 0.75}}>{said}</span>;
  return (
    <span style={{display: 'inline-flex', alignItems: 'center', gap: 6, flexShrink: 0}}>
      {press.map((key, i) => (
        <span key={i} style={{display: 'inline-flex', alignItems: 'center', gap: 6}}>
          {i > 0 && word('then')}
          <Caps keys={key} />
        </span>
      ))}
      {or && (
        <>
          {word('or')}
          <Caps keys={or} />
        </>
      )}
      {to && (
        <>
          {word('to')}
          <Caps keys={to} />
        </>
      )}
    </span>
  );
}

/** Keys on the page itself are quieter than its text. */
export const Quiet = ({children}: {children: ReactNode}) => <span style={{display: 'inline-flex', color: 'var(--color-text-secondary)', flexShrink: 0}}>{children}</span>;

/** A tooltip that says what the thing under it is and which keys do the same. */
export function Hinted({label, of, children}: {label: string; of: Key | undefined; children: ReactNode}) {
  const {isMobile} = useAppShellMobile();
  if (isMobile || !of) return children;
  return (
    <Tooltip
      placement="end"
      delay={600}
      hasHoverIndication={false}
      focusTrigger="never"
      content={
        <HStack gap={2} vAlign="center">
          {label}
          <Keys of={of} />
        </HStack>
      }>
      {children}
    </Tooltip>
  );
}
