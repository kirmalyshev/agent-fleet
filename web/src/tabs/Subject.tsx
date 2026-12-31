// What a finding is about (#2918), by its `subject` field: each part a link to that item, where
// the board has it.
import {Link} from '@astryxdesign/core/Link';
import {Text} from '@astryxdesign/core/Text';
import {AgentLink} from '../agentLink.tsx';
import type {Board} from '../board.ts';
import {home, shortId} from '../findings.ts';
import {taskAddress} from '../taskView.ts';

export const worktreeAddress = (key: string) => `#worktrees/${encodeURIComponent(key)}`;
export const resourceAddress = (key: string) => `#resources/${encodeURIComponent(key)}`;

function Part({part, state}: {part: string; state: Board['state']}) {
  const to = part in state.tasks ? taskAddress(part)
    : part in state.worktrees ? worktreeAddress(part)
    : part in state.resources ? resourceAddress(part)
    : part in state.hosts ? '#hosts'
    : null;
  if (part in state.agents) return <AgentLink agent={part} color="secondary" />;
  if (to) return <Link href={to} hasUnderline><Text type="code" color="secondary" wordBreak="break-word">{home(part)}</Text></Link>;
  // Only these two say by themselves what they name.
  const gone = part.startsWith('agent:') ? `${shortId(part)} (not up any more)` : part.startsWith('task:') ? `${part} (not on the board any more)` : home(part);
  return <Text type="code" color="secondary" wordBreak="break-word">{gone}</Text>;
}

export function Subject({subject, state}: {subject: string; state: Board['state']}) {
  return (
    <Text display="block" wordBreak="break-word">
      {subject.split(' + ').map((part, i) => (
        <span key={part}>
          {i > 0 && ' + '}
          <Part part={part} state={state} />
        </span>
      ))}
    </Text>
  );
}
