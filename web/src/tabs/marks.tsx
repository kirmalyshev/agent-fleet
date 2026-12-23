// The small marks rows share: a state with its word, findings, and a path cut to `~/`.
import {useMediaQuery} from '@astryxdesign/core/hooks';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {StatusDot} from '@astryxdesign/core/StatusDot';
import {Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import {Tooltip} from '@astryxdesign/core/Tooltip';
import {findingPlain, home} from '../findings.ts';
import type {Flag, TaskRef} from '../fleet.ts';
import {webUrl} from '../inbox.ts';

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

/**
 * A task as a link to its issue or PR, with its title and state on hover or focus. A screen that
 * cannot hover shows them under the link, and a task with no address always does.
 */
export function Task({task}: {task: TaskRef}) {
  const isTouch = useMediaQuery('(max-width: 640px), (hover: none)');
  const about = [task.title, task.state].filter(Boolean).join(' · ');
  const hasLink = webUrl(task.url);
  return (
    <VStack>
      <Text type="code" display="block" wordBreak="break-word">
        {hasLink ? (
          <Link href={task.url!} isExternalLink tooltip={about}>{task.name}</Link>
        ) : (
          task.name
        )}
      </Text>
      {(isTouch || !hasLink) && <Text type="supporting" color="secondary" wordBreak="break-word">{about}</Text>}
    </VStack>
  );
}

export function Path({path}: {path: string}) {
  const cut = home(path);
  const text = <Text type="code" color="secondary" wordBreak="break-all">{cut}</Text>;
  return cut === path ? text : <Tooltip content={path}>{text}</Tooltip>;
}
