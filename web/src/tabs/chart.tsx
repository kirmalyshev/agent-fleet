// What the cards of numbers share (#1715, #2008): their colours, and the box of details a mark
// shows when it is pointed at, focused or tapped.
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import {useEffect, useLayoutEffect, useRef, useState, type CSSProperties, type FocusEvent, type PointerEvent} from 'react';

export const COLORS = ['indigo', 'cyan', 'orange', 'teal', 'pink', 'green', 'brown'].map(name => `var(--color-data-categorical-${name})`);
export const RAIL = 'var(--color-background-muted)';
/** A button that looks like what is in it. */
export const BARE: CSSProperties = {font: 'inherit', color: 'inherit', border: 0, background: 'none', padding: 0, cursor: 'default', minWidth: 0};

export type Tip = {title: string; facts: [string, string][]; group?: number; x: number; y: number};
export type Point = (title: string, facts: [string, string][], group?: number) => Record<string, unknown>;

/** Beside the point, and inside the window. Ours: the library's cards hang on one element, this follows the pointer. */
export function TipBox({tip}: {tip: Tip}) {
  const box = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const node = box.current!;
    const {width, height} = node.getBoundingClientRect();
    node.style.left = `${Math.max(8, Math.min(tip.x + 14, innerWidth - width - 8))}px`;
    node.style.top = `${tip.y + 18 + height > innerHeight ? Math.max(8, tip.y - height - 12) : tip.y + 18}px`;
  }, [tip]);
  return (
    <div ref={box} role="status" style={{position: 'fixed', zIndex: 10, pointerEvents: 'none', maxWidth: 290, padding: '12px 14px', background: 'var(--color-background-popover)', border: '1px solid var(--color-border-emphasized)', boxShadow: '0 6px 24px #0004'}}>
      <VStack gap={0.5}>
        <Text weight="bold">{tip.title}</Text>
        {tip.facts.map(([label, value]) => (
          <HStack key={label} gap={4} hAlign="between">
            <Text type="supporting" color="secondary">{label}</Text>
            {/* The words wrap, not the value, unless it is a long name itself. */}
            <div style={{display: 'flex', flexShrink: 0, maxWidth: '60%'}}><Text type="supporting" hasTabularNumbers>{value}</Text></div>
          </HStack>
        ))}
      </VStack>
    </div>
  );
}

// The bars and rails are ours too: the library's progress bar has one value and no colour a series.
export const Swatch = ({color}: {color: string}) => (
  <span aria-hidden="true" style={{display: 'block', width: 10, height: 10, background: color, flexShrink: 0}} />
);

/** The tip shown, and what gives a mark its handlers. Escape hides it. */
export function useTip() {
  const [tip, setTip] = useState<Tip | null>(null);
  useEffect(() => {
    const hide = (event: KeyboardEvent) => { if (event.key === 'Escape') setTip(null); };
    addEventListener('keydown', hide);
    return () => removeEventListener('keydown', hide);
  }, []);
  const point: Point = (title, facts, group) => {
    const at = (x: number, y: number) => setTip({title, facts, group, x, y});
    const under = (node: Element) => {
      const box = node.getBoundingClientRect();
      at(box.left, box.bottom - 10);
    };
    return {
      onPointerMove: (event: PointerEvent) => at(event.clientX, event.clientY),
      onPointerLeave: () => setTip(null),
      // A tap, and Enter.
      onClick: (event: {currentTarget: Element; clientX: number; clientY: number}) => (event.clientX || event.clientY ? at(event.clientX, event.clientY) : under(event.currentTarget)),
      onFocus: (event: FocusEvent) => { if (event.target.matches(':focus-visible')) under(event.target); },
      onBlur: () => setTip(null),
    };
  };
  return {tip, setTip, point};
}
