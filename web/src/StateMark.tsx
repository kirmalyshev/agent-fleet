// A state as a dot in its hue (#1504): needs you, working, stuck, idle. A colour never stands
// alone: whoever draws one says the state too, in the group's heading or in a word.
import {StatusDot} from '@astryxdesign/core/StatusDot';

export type Mark = 'needs' | 'working' | 'stuck' | 'idle';

const HUE: Record<Mark, string> = {needs: 'orange', working: 'yellow', stuck: 'red', idle: 'gray'};

export function StateMark({state, label}: {state: Mark; label: string}) {
  // StatusDot has no amber or orange of its own, so the hue is the theme's family token.
  return <StatusDot variant="neutral" label={label} style={{backgroundColor: `var(--color-icon-${HUE[state]})`}} />;
}
