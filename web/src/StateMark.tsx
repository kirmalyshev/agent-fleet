// An agent's state as a mark (#1465), the same wherever one is drawn: the shape says it, the hue
// helps, and the word says it to whoever cannot see the shape.
import {HStack} from '@astryxdesign/core/Layout';
import {Spinner} from '@astryxdesign/core/Spinner';
import {Text} from '@astryxdesign/core/Text';
import {Circle, CircleCheck, CircleDashed, CircleSlash, MessageCircleQuestion, Minus, TriangleAlert} from 'lucide-react';

/** `proposed` is a goal nobody has accepted; `asking` needs a person; `read` is done and looked at; `none`, nothing is known. */
export type Mark = 'asking' | 'working' | 'done' | 'read' | 'idle' | 'none' | 'stuck' | 'down' | 'proposed';

const SHAPES: Record<Exclude<Mark, 'working'>, {icon: typeof Circle; hue: string}> = {
  asking: {icon: MessageCircleQuestion, hue: 'orange'},
  done: {icon: CircleCheck, hue: 'green'},
  read: {icon: CircleCheck, hue: 'gray'},
  idle: {icon: Circle, hue: 'gray'},
  none: {icon: Minus, hue: 'gray'},
  stuck: {icon: TriangleAlert, hue: 'red'},
  down: {icon: CircleSlash, hue: 'gray'},
  proposed: {icon: CircleDashed, hue: 'gray'},
};

/** The mark of a state the hub or a host names. */
export const markOf = (state: string | undefined): Mark =>
  state === 'blocked' ? 'asking' : state === 'working' || state === 'done' || state === 'idle' || state === 'stuck' || state === 'down' ? state : 'none';

export function StateMark({state, label}: {state: Mark; label: string}) {
  if (state === 'working') return <Spinner size="sm" aria-label={label} data-mark={state} />;
  const {icon: Shape, hue} = SHAPES[state];
  return (
    <span role="img" aria-label={label} title={label} data-mark={state} style={{display: 'inline-flex', flexShrink: 0, color: `var(--color-icon-${hue})`}}>
      <Shape size={16} />
    </span>
  );
}

/** A table's state cell: the mark and the word. */
export function AgentState({state, word = state}: {state: string; word?: string}) {
  return (
    <HStack gap={1.5} vAlign="center">
      <StateMark state={markOf(state)} label={state} />
      {/* A blocker's words can be long: two lines of them, all under the pointer. */}
      <Text type="supporting" color="secondary" maxLines={2}>{word}</Text>
    </HStack>
  );
}
