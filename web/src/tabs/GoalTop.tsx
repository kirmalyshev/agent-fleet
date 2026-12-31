// The first thing on a goal's page (#2918): one sentence on what holds the goal, and one action.
// It says only what the hub knows; a case the program cannot know is not shown.
import {useState} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Heading, Text} from '@astryxdesign/core/Text';
import type {Board} from '../board.ts';
import type {GoalPage} from '../goals.ts';
import {ago, day, plural, short} from '../goalsView.ts';
import {Accept, Give} from './GoalActs.tsx';
import {agentsOf, Dim, Words, type Paneof} from './goalParts.tsx';
import {isStageWait} from './GoalStages.tsx';
import {grouped} from './GoalWay.tsx';

/** A time today by the clock, an earlier one by the day. */
const since = (at: string, now: number) =>
  new Date(at).toDateString() === new Date(now).toDateString() ? new Date(at).toLocaleTimeString('en-GB', {hour: '2-digit', minute: '2-digit'}) : day(at);

type Top = {hue: 'orange' | 'red' | 'green' | 'border-emphasized'; head: string; next?: string; action?: {label: string; href: string; isOut?: boolean} | 'give' | 'accept';
  /** The item it says, which the page does not list again. */ said?: {wait?: string; ask?: string};
  /** It shows the lead's last words, which "Who answers" then does not repeat. */ hasSaid?: boolean;
  /** What the third line says after its counts. */ also?: string;
  /** The third line says what runs, though nothing is counted as waiting. */ saysRunning?: boolean};

export function topOf(goal: GoalPage, board: Board, now: number, pane: string | null): Top {
  const {lead, counts, closing, change, said} = goal;
  // A round and a summary stand above, with their own buttons (#3035). A paused goal takes neither.
  const {course} = goal;
  if (course?.state === 'active' && course.at.stage === 'interview' && course.at.round) return {hue: 'orange', head: 'Your lead’s questions wait, above.'};
  if (course?.state === 'active' && course.at.stage === 'summary') return {hue: 'orange', head: 'The summary waits for your yes, above.'};
  const wait = goal.forYou.find(w => !isStageWait(w.what));
  if (wait) {
    const top = {hue: 'orange' as const, head: wait.what, said: {wait: wait.id}, also: wait.agentGone ? 'The agent that asked is gone.' : undefined};
    if (wait.pr) return {...top, next: `Next: look at PR #${wait.pr.number}`, action: {label: `Open PR #${wait.pr.number}`, href: wait.pr.url, isOut: true}};
    if (!lead || lead.gone) return {...top, next: 'Next: give the goal to a new lead', action: 'give'};
    const next = `Next: tell ${short(lead.agent)} in its`;
    if (pane) return {...top, next: `${next} pane`, action: {label: 'Open pane', href: pane}};
    const host = (agentsOf(board) as Record<string, {host?: string}>)[lead.agent]?.host;
    return {...top, next: `${next} window${host ? `, on the computer ${host}` : ''}.`};
  }
  const asks = goal.asks.flatMap(a => {
    const item = board.inbox?.find(i => i.id === a.id);
    return item && !item.answer ? [{...a, item}] : [];
  });
  if (asks.length) {
    const [{id, item}] = asks;
    // Two questions may hold one task.
    const held = new Set(asks.flatMap(({holds}) => (holds ? [holds.task ?? holds.url ?? holds.title] : []))).size;
    const choices = asks.length === 1 ? 'One choice of yours' : `${asks.length} choices of yours`;
    return {
      hue: 'orange',
      said: {ask: id},
      head: `${choices} ${held ? `${asks.length === 1 ? 'holds' : 'hold'} ${plural(held, 'task')}` : asks.length === 1 ? 'waits' : 'wait'}, since ${since(item.ask.since, now)}.`,
      next: item.ask.question,
      action: {label: 'Choose', href: `#inbox/${encodeURIComponent(id)}`},
    };
  }
  // The card under this one holds what is decided on, and its buttons.
  if (closing) return {hue: 'green', head: `${short(closing.by)} says the goal is reached, ${ago(closing.at, now)}. ${counts.done} of ${counts.all} tasks done.`, next: 'Next: your yes or no, below.'};
  if (change) return {hue: 'orange', head: `${short(change.by)} asks to change the goal, ${ago(change.at, now)}.`, next: 'Next: your yes or no, below.'};
  if (lead?.gone) return {hue: 'red', head: `No lead${lead.goneSince ? ` since ${since(lead.goneSince, now)}` : ''}: ${short(lead.agent)} is gone.`, next: 'Next: give the goal to a new lead', action: 'give', saysRunning: true};
  if (!lead) {
    const askedAt = board.goals?.rows.find(r => r.id === goal.id)?.askedAt;
    return {hue: 'red', head: 'No lead yet.', next: askedAt ? 'Next: the coordinator names one, or give it to a lead yourself' : 'Next: give it to a lead', action: 'give'};
  }
  if (goal.words.canAccept) return {hue: 'orange', head: 'The words wait for your yes.', next: 'Next: accept them, or reword the goal.', action: 'accept'};
  if (goal.waits) return {hue: 'orange', head: `Waits for you: ${goal.waits}.`};
  const by = said?.by ?? undefined;
  return {
    hue: 'border-emphasized',
    head: 'Nothing waits for you.',
    hasSaid: !!said,
    next: said && `“${said.text}” ${[by && short(by), ago(said.at, now)].filter(Boolean).join(' · ')}`,
  };
}

export function GoalTop({goal, board, now, paneOf, leads, token}: {goal: GoalPage; board: Board; now: number; paneOf: Paneof; leads: string[]; token: string}) {
  const {isMobile} = useAppShellMobile();
  const [isGive, setGive] = useState(false);
  const pane = goal.lead && !goal.lead.gone ? paneOf(goal.lead.agent) : null;
  const top = topOf(goal, board, now, pane);
  const {hue, head, next, action, also} = top;
  const inWork = grouped(goal, board).of.working.length;
  const running = inWork ? `${plural(inWork, 'task')} ${inWork === 1 ? 'runs' : 'run'}.` : 'Nothing runs.';
  const press = action === 'give'
    ? <Button variant="primary" size={isMobile ? 'md' : undefined} label="Give to a lead" onClick={() => setGive(true)} />
    : action === 'accept'
    ? <Accept key={goal.words.version} goal={goal} token={token} />
    : action && <Button variant="primary" size={isMobile ? 'md' : undefined} label={action.label} href={action.href} target={action.isOut ? '_blank' : undefined} />;
  return (
    <Card padding={0}>
      <div data-top="" style={{borderInlineStart: `6px solid var(--color-${hue === 'border-emphasized' ? hue : `text-${hue}`})`, padding: 'var(--spacing-4)'}}>
        <HStack gap={4} vAlign="center" wrap="wrap">
          <StackItem size="fill" style={{minWidth: isMobile ? '100%' : 0, flexBasis: 0}}>
            <VStack gap={1}>
              <Heading level={3} accessibilityLevel={2} wordBreak="break-word">{head}</Heading>
              {next && <Words><Text weight="semibold">{next}</Text></Words>}
              {(goal.waits > 0 || top.saysRunning) && <Dim>{[goal.waits > 0 ? `Waits for you: ${goal.waits} · ${running}` : running, also].filter(Boolean).join(' ')}</Dim>}
            </VStack>
          </StackItem>
          {press && (isMobile ? <VStack style={{width: '100%'}}>{press}</VStack> : press)}
        </HStack>
      </div>
      {isGive && <Give goal={goal} leads={leads} token={token} onClose={() => setGive(false)} />}
    </Card>
  );
}
