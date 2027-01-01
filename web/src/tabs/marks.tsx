// The small marks rows share: a state with its word, findings, a path cut to `~/`
// and a long text folded.
import {stateWord} from '../taskView.ts';
import {useMediaQuery} from '@astryxdesign/core/hooks';
import {useEffect, useLayoutEffect, useRef, useState, type KeyboardEvent, type ReactNode} from 'react';
import {Banner} from '@astryxdesign/core/Banner';
import {Collapsible} from '@astryxdesign/core/Collapsible';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {StatusDot} from '@astryxdesign/core/StatusDot';
import {Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import {Tooltip} from '@astryxdesign/core/Tooltip';
import {AgentLinksList} from '../agentLink.tsx';
import {ExtLink} from '../ExtLink.tsx';
import {findingPlain, home, matches, shortId} from '../findings.ts';
import {setOpen, useKept} from '../inboxStore.ts';
import type {Flag, TaskRef} from '../fleet.ts';
import {webUrl} from '../inbox.ts';

const DOTS: Record<string, 'success' | 'warning' | 'neutral'> = {
  working: 'success',
  blocked: 'warning',
  failed: 'warning',
  unknown: 'warning',
  'input-required': 'warning',
};

/** A task's state, or a gate's; an agent's is `AgentState`. */
export function State({state}: {state: string}) {
  return (
    <HStack gap={1.5} vAlign="center">
      <StatusDot variant={DOTS[state] ?? 'neutral'} label={stateWord(state)} />
      <Text type="supporting" color="secondary">{stateWord(state)}</Text>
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

/** A coordinator holds dozens of tasks; a row shows these and folds the rest. */
const SHOWN_TASKS = 3;

export function TaskList({tasks}: {tasks: TaskRef[]}) {
  const [isOpen, setOpen] = useState(false);
  const rest = tasks.slice(SHOWN_TASKS);
  return (
    <VStack gap={1}>
      {tasks.slice(0, SHOWN_TASKS).map(t => (
        <Task key={t.name} task={t} />
      ))}
      {rest.length > 0 && (
        <Collapsible isOpen={isOpen} onOpenChange={setOpen} trigger={<Text type="supporting" color="secondary">{`${rest.length} more`}</Text>}>
          {isOpen && (
            <VStack gap={1}>
              {rest.map(t => (
                <Task key={t.name} task={t} />
              ))}
            </VStack>
          )}
        </Collapsible>
      )}
    </VStack>
  );
}

/**
 * A task as a link to its issue or PR, with its title and state on hover or focus. A screen that
 * cannot hover shows them under the link, and a task with no address always does.
 */
function Task({task}: {task: TaskRef}) {
  // A narrow cell breaks after `/` or before `#`, never inside the number.
  const name = task.name.replace(/\//g, '/\u200B').replace(/#/g, '\u200B#');
  const isTouch = useMediaQuery('(max-width: 640px), (hover: none)');
  const about = [task.title, task.state].filter(Boolean).join(' · ');
  const hasLink = webUrl(task.url);
  return (
    <VStack>
      <Text type="code" display="block" wordBreak="break-word">
        {hasLink ? (
          <ExtLink href={task.url!} tooltip={about}>{name}</ExtLink>
        ) : (
          name
        )}
      </Text>
      {(isTouch || !hasLink) && <Text type="supporting" color="secondary" wordBreak="break-word">{about}</Text>}
    </VStack>
  );
}

/** The agents behind the lead a row names (#1718). A filter that finds one opens this while it holds. */
export function Members({id, agents, where, more, withRuns}: {id: string; agents: string[]; where?: string | null; more?: string; /** Under a task: each agent's program and model too (#3258). */ withRuns?: boolean}) {
  const {open, filter} = useKept();
  if (!agents.length && !more) return null;
  const key = `members:${id}`;
  const rest = [where, more].filter(Boolean).join(' · ');
  return (
    <Collapsible isOpen={open[key] ?? (!!filter.trim() && matches(filter, ...agents.map(shortId)))} onOpenChange={next => setOpen(key, next)} trigger={<Text type="supporting" color="secondary">Details</Text>}>
      <Text type="supporting" color="secondary" wordBreak="break-word">
        {agents.length > 0 && <>{agents.length > 1 ? 'agents ' : 'agent '}<AgentLinksList agents={agents} type="supporting" withRuns={withRuns} /></>}
        {agents.length > 0 && rest && ' · '}
        {rest}
      </Text>
    </Collapsible>
  );
}

/** The one item the tab's address names: marked, and in view once per visit. */
export function Marked({isMarked, children}: {isMarked: boolean; children: ReactNode}) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (isMarked) ref.current?.scrollIntoView({block: 'center'});
  }, [isMarked]);
  if (!isMarked) return children;
  return <div ref={ref} data-marked="" style={{outline: '2px solid var(--color-text-primary)', borderRadius: 'var(--radius-element)'}}>{children}</div>;
}

/** Over a tab whose address names something that is not there. */
export const Gone = ({says}: {says: string}) => <Banner status="warning" title={says} />;

export function Path({path}: {path: string}) {
  const cut = home(path);
  const text = <Text type="code" color="secondary" wordBreak="break-all">{cut}</Text>;
  return cut === path ? text : <Tooltip content={path}>{text}</Tooltip>;
}

/**
 * A text folded after three lines; a tap or Enter opens it. A short one is just text. Ours: the
 * library's collapsible has a trigger of its own, and here the text is the trigger.
 */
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
    <Text ref={ref} type={type} color={color} display="block" maxLines={isOpen ? 0 : 3} hasTruncateTooltip={false} {...opens}>
      {children}
    </Text>
  );
}
