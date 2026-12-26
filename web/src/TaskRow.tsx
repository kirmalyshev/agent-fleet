// One row of the list of work sent to the coordinator, from the board or from a chat (#2192).
import {useLayoutEffect, useRef, useState} from 'react';
import {Button} from '@astryxdesign/core/Button';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {IconButton} from '@astryxdesign/core/IconButton';
import {Icon} from '@astryxdesign/core/Icon';
import {StatusDot} from '@astryxdesign/core/StatusDot';
import {Text} from '@astryxdesign/core/Text';
import {X} from 'lucide-react';
import {SentFiles} from './Attach.tsx';
import {plain} from './attach.ts';
import {age, type ChatTask, type Given, type Started} from './board.ts';
import {startedTree, taskSays, type Says} from './started.ts';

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
  /** Why it could not be cleared, or why it is not delivered. */
  note?: string;
};

export const ofGiven = (g: Given): Line => ({id: g.id, state: g.state, says: taskSays(g), text: g.text, since: g.since, from: [], agents: g.agents ?? [], report: g.answer ?? undefined});

export const ofChat = (t: ChatTask): Line => ({
  id: t.id,
  state: t.state,
  says: taskSays(t.outcome === 'answered' ? {state: t.state, outcome: 'done'} : t),
  text: t.words,
  since: t.since,
  from: ['from a chat', t.repo],
  agents: t.agents,
  report: t.report ?? undefined,
});

/** The dot's column and the gap: what stands under the words starts where they do. */
export const UNDER_WORDS = 'calc(8px + var(--spacing-2))';
/** A ghost button's own padding taken off, so that its words start where the text does. */
export const FLUSH = {marginInlineStart: 'calc(-1 * var(--spacing-3))'} as const;

/** The report, two lines of it until opened; the button only where something is cut. */
function Report({text}: {text: string}) {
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
      {isCut && <Button label={isWhole ? 'Close the report' : 'Whole report'} size="sm" variant="ghost" style={FLUSH} onClick={() => setWhole(!isWhole)} />}
    </VStack>
  );
}

/** `hasHosts`: the fleet has more than one machine, so the line names the agent's. */
export function TaskRow({line, skew, hasHosts, onClear}: {line: Line; skew: number; hasHosts: boolean; onClear?: (button: HTMLElement, isKeys: boolean) => void}) {
  const {says, text, agents} = line;
  // The agent that does the work: the last of its tree; the others are counted.
  const tree = startedTree(agents);
  const agent = tree.at(-1)?.agent;
  const who = agent && [agent.id.split('/').pop() + (tree.length > 1 ? ` +${tree.length - 1}` : ''), ...(hasHosts && agent.host ? [agent.host] : [])];
  const small = [...line.from, ...(line.said ? [line.said] : [...(who ?? []), says.word.toLowerCase(), ...(line.since ? [`${age(Date.now() + skew - Date.parse(line.since))} ago`] : [])])];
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
            {small.join(' · ')}
          </Text>
        </StackItem>
        {onClear && <IconButton label={`Clear from the list, the task goes on: ${plain(text)}`} tooltip="Clear from the list; the work goes on" size="sm" variant="ghost" icon={<Icon icon={X} />} data-clear="" onClick={event => onClear(event.currentTarget, event.detail === 0)} />}
      </HStack>
      {(line.note || line.report) && (
        <div style={{paddingInlineStart: UNDER_WORDS}}>
          {line.note && (
            <Text type="supporting" color="secondary" display="block" wordBreak="break-word">
              {line.note}
            </Text>
          )}
          {line.report && <Report text={line.report} />}
        </div>
      )}
    </VStack>
  );
}
