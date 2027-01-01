// One row of the list of work sent to the coordinator, from the board or from a chat (#2192).
import {useLayoutEffect, useRef, useState, type ReactNode} from 'react';
import {Button} from '@astryxdesign/core/Button';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {IconButton} from '@astryxdesign/core/IconButton';
import {Link} from '@astryxdesign/core/Link';
import {Icon} from '@astryxdesign/core/Icon';
import {StatusDot} from '@astryxdesign/core/StatusDot';
import {Text} from '@astryxdesign/core/Text';
import {X} from 'lucide-react';
import {AgentLink} from './agentLink.tsx';
import {SentFiles} from './Attach.tsx';
import {plain} from './attach.ts';
import {age, type ReportCard, type ChatTask, type Given, type Started} from './board.ts';
import {agentSays, startedTree, taskSays, type Says} from './started.ts';

export type Line = {
  id: string;
  state: Given['state'];
  says: Says;
  text: string;
  since?: string;
  /** What stands in the small line before the agent and the state. */
  from: string[];
  /** Instead of agent, state and age. */
  said?: string;
  agents: Started[];
  /** The coordinator's words on it. */
  report?: string;
  /** The card the report speaks of (#3251). */
  card?: ReportCard;
  /** Why it could not be cleared, or why it is not delivered. */
  note?: string;
  /** The board's own task of this line; a chat's has none. */
  given?: Given;
};

export const ofGiven = (g: Given): Line => ({id: g.id, state: g.state, says: taskSays(g), text: g.text, since: g.since, from: [], agents: g.agents ?? [], report: g.answer ?? undefined, card: g.card, given: g});

export const ofChat = (t: ChatTask): Line => ({
  id: t.id,
  state: t.state,
  says: taskSays(t.outcome === 'answered' ? {state: t.state, outcome: 'done'} : t),
  text: t.words,
  since: t.since,
  from: ['from a chat', t.repo],
  agents: t.agents,
  report: t.report ?? undefined,
  card: t.card,
});

/**
 * The board's tasks and the chats' as one list, newest first. The board's stay in the order the
 * hub sends them; each chat's goes in before the first of them that is older.
 */
export function oneList(board: Line[], chats: Line[]): Line[] {
  const newer = (a: Line, b: Line) => Date.parse(a.since!) - Date.parse(b.since!);
  const rest = [...chats].sort((a, b) => newer(b, a));
  const list = board.flatMap(line => {
    const before = rest.findIndex(chat => newer(chat, line) <= 0);
    return [...rest.splice(0, before < 0 ? rest.length : before), line];
  });
  return [...list, ...rest];
}

/** The dot's column and the gap: what stands under the words starts where they do. */
export const UNDER_WORDS = 'calc(8px + var(--spacing-2))';
/** A ghost button's own padding taken off, so that its words start where the text does. */
export const FLUSH = {marginInlineStart: 'calc(-1 * var(--spacing-3))'} as const;

/** The report, two lines of it until opened; the button only where something is cut. */
function Report({text, children}: {text: string; /** What stands under it: a press to close the whole of it comes last. */ children?: ReactNode}) {
  const box = useRef<HTMLDivElement>(null);
  const [isWhole, setWhole] = useState(false);
  const [isCut, setCut] = useState(false);
  useLayoutEffect(() => {
    const line = box.current?.firstElementChild;
    if (line && !isWhole) setCut(line.scrollHeight > line.clientHeight + 1);
  });
  return (
    <VStack gap={1} hAlign="start">
      <div ref={box} style={{alignSelf: 'stretch'}}>
        <Text type="supporting" color="secondary" display="block" wordBreak="break-word" maxLines={isWhole ? undefined : 2} hasTruncateTooltip={false} style={isWhole ? {whiteSpace: 'pre-wrap'} : undefined}>
          {text}
        </Text>
      </div>
      {isCut && !isWhole && <Button label="Whole report" size="sm" variant="ghost" style={FLUSH} onClick={() => setWhole(true)} />}
      {children && <div style={{alignSelf: 'stretch'}}>{children}</div>}
      {isCut && isWhole && <Button label="Close the report" size="sm" variant="ghost" style={FLUSH} onClick={() => setWhole(false)} />}
    </VStack>
  );
}

/** Plain where the list itself says it is not up: the board can be a moment behind. */
const StartedName = ({agent}: {agent: Started}) => (agent.state ? <AgentLink agent={agent.id} type="supporting" /> : <>{agent.id.split('/').pop()}</>);

/** One agent of a task, under its row once '+N' is opened. */
function AgentRow({agent, depth}: {agent: Started; depth: number}) {
  const says = agentSays(agent);
  return (
    <HStack gap={2} vAlign="center" data-started={agent.id} style={{paddingInlineStart: `calc(${UNDER_WORDS} + ${depth * 16}px)`}}>
      <StatusDot variant="neutral" label={says.word} style={{backgroundColor: `var(--color-icon-${says.hue})`, flexShrink: 0}} />
      <StackItem size="fill" style={{minWidth: 0}}>
        <Text type="supporting" display="block" maxLines={1} hasTruncateTooltip={false}>
          <StartedName agent={agent} />
        </Text>
      </StackItem>
      <Text type="supporting" color="secondary">
        {[agent.host, says.word].filter(Boolean).join(' · ')}
      </Text>
    </HStack>
  );
}

/** `hasHosts`: the fleet has more than one machine, so the line names the agent's. */
export function TaskRow({line, skew, hasHosts, onClear, end, under}: {line: Line; /** Under its report. */ end?: ReactNode; skew: number; hasHosts: boolean; onClear?: (button: HTMLElement, isKeys: boolean) => void; under?: ReactNode}) {
  const {says, text, agents} = line;
  // The agent that does the work: the last of its tree; '+N' opens the task's others.
  const tree = startedTree(agents);
  const agent = line.said ? undefined : tree.at(-1)?.agent;
  const [isTree, setTree] = useState(false);
  const came = line.said ?? [says.word.toLowerCase(), ...(line.since ? [`${age(Date.now() + skew - Date.parse(line.since))} ago`] : [])].join(' · ');
  return (
    <VStack gap={1} data-given={line.state} data-line={line.id}>
      <SentFiles text={text} />
      <HStack gap={2} vAlign="center">
        <StatusDot variant="neutral" label={says.word} style={{backgroundColor: `var(--color-icon-${says.hue})`, flexShrink: 0}} />
        <StackItem size="fill" style={{minWidth: 0}}>
          <Text display="block" maxLines={1} hasTruncateTooltip={false}>
            {plain(text)}
          </Text>
          <Text type="supporting" color="secondary" display="block" wordBreak="break-word">
            {line.from.map(part => `${part} · `)}
            {agent && (
              <>
                <StartedName agent={agent} />
                {tree.length > 1 && (
                  <>
                    {' '}
                    <Link type="supporting" hasUnderline href="#inbox" aria-expanded={isTree} onClick={event => (event.preventDefault(), setTree(!isTree))}>
                      +{tree.length - 1}
                    </Link>
                  </>
                )}
                {hasHosts && agent.host && ` · ${agent.host}`}
                {' · '}
              </>
            )}
            {/* The state and its age wrap together. */}
            <span style={{whiteSpace: 'nowrap'}}>{came}</span>
          </Text>
        </StackItem>
        {onClear && <IconButton label={`Clear from the list, the task goes on: ${plain(text)}`} tooltip="Clear from the list; the work goes on" size="sm" variant="ghost" icon={<Icon icon={X} />} data-clear="" onClick={event => onClear(event.currentTarget, event.detail === 0)} />}
      </HStack>
      {isTree && tree.map(({agent, depth}) => <AgentRow key={agent.id} agent={agent} depth={depth} />)}
      {(line.note || line.report) && (
        <div style={{paddingInlineStart: UNDER_WORDS}}>
          {line.note && (
            <Text type="supporting" color="secondary" display="block" wordBreak="break-word">
              {line.note}
            </Text>
          )}
          {line.report && <Report text={line.report}>{end}</Report>}
        </div>
      )}
      {under}
    </VStack>
  );
}
