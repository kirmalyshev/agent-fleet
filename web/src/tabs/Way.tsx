// A goal's row in the lists (#2576): how far it is, and why it moves or does not. The hub works
// both out; this page only draws them.
import {Link} from '@astryxdesign/core/Link';
import {Text} from '@astryxdesign/core/Text';
import type {Holds as Held, Way} from '../goals.ts';
import {goalAddress, spelled} from '../goalsView.ts';
import {when} from '../orderWords.ts';

const HUES = {done: 'var(--color-text-green)', working: 'var(--color-text-primary)', yours: 'var(--color-text-orange)', held: 'var(--color-text-orange)', todo: 'var(--color-border-emphasized)'};
const KINDS = ['done', 'working', 'yours', 'held', 'todo'] as const;
const SAYS = {done: 'done', working: 'with an agent', yours: 'for you', held: 'held', todo: 'not begun'};

export function Bar({way, width = 160, isHeldGrey}: {way?: Way; width?: number | string; /** Orange is only what waits for the person. */ isHeldGrey?: boolean}) {
  if (!way) return null;
  const all = KINDS.reduce((n, k) => n + way[k], 0);
  if (!all) return <Text type="supporting" color="secondary">No task yet</Text>;
  // A segment a task; past 20 a block a kind, or they are too thin to see.
  const parts = all > 20 ? KINDS.filter(k => way[k]).map(k => [k, way[k]] as const) : KINDS.flatMap(k => Array.from({length: way[k]}, () => [k, 1] as const));
  const isFixed = typeof width === 'number';
  const label = KINDS.filter(k => way[k]).map(k => `${way[k]} ${SAYS[k]}`).join(', ');
  return (
    <span role="img" aria-label={`Tasks: ${label}`} style={{display: 'flex', alignItems: 'center', gap: 8, width: isFixed ? undefined : width}}>
      <span style={{display: 'flex', gap: 2, width: isFixed ? width : undefined, flex: isFixed ? undefined : 1}}>
        {parts.map(([k, n], i) => <span key={i} style={{flex: n, height: 8, background: k === 'held' && isHeldGrey ? HUES.todo : HUES[k]}} />)}
      </span>
      <Text type="supporting" color="secondary" hasTabularNumbers textWrap="nowrap">{`${way.done} of ${all}`}</Text>
    </span>
  );
}

/** "5 h", "1 day", "3 days". */
const lasted = (since: string, now: number) => spelled(since, now).replace(/^1 d$/, '1 day').replace(/ d$/, ' days');

/** The line under a goal's words; the goal's page is where it is answered. */
export function Holds({id, holds, now}: {id: string; holds?: Held; now: number}) {
  if (!holds) return null;
  // A pause is somebody's choice, not a fault.
  const color = holds.line === 'moves' || holds.line === 'paused' ? 'var(--color-text-secondary)' : 'var(--color-text-orange)';
  return (
    <Link href={goalAddress(id)}>
      <Text type="supporting" display="block" wordBreak="break-word" maxLines={2}>
        <span style={{color, fontWeight: holds.line === 'operator' ? 600 : 400}}>{[holds.text, holds.since ? `, ${lasted(holds.since, now)}` : '', holds.until ? `, until ${when(holds.until, now)}` : '', holds.rest ? `: ${holds.rest}` : ''].join('')}</span>
      </Text>
    </Link>
  );
}
