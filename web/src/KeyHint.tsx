// The small keys beside a thing they do, drawn from the table (`keys.ts`). A phone shows none.
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Kbd} from '@astryxdesign/core/Kbd';
import {HStack} from '@astryxdesign/core/Layout';
import {Tooltip} from '@astryxdesign/core/Tooltip';
import type {ReactNode} from 'react';
import type {Key} from './keys.ts';

/** One press: `mod+k` is two caps. The library's, which names each key to a screen reader. */
export function Caps({keys}: {keys: string}) {
  // The library spells `backquote` out. A cap takes its colour from the words around it.
  return <Kbd keys={keys.replace('backquote', '`')} style={{color: 'inherit'}} />;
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
