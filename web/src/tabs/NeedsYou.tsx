// The top of "In order" (#3299): everything that needs the person, over all goals, answered in its
// place. Each card is the one the Inbox or the goal's page has; only its place is new.
import {useLayoutEffect, useRef, useState} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Link} from '@astryxdesign/core/Link';
import {Heading, Text} from '@astryxdesign/core/Text';
import type {Board} from '../board.ts';
import {GOAL_PATHS, type GoalPage} from '../goals.ts';
import {goalAddress, plural} from '../goalsView.ts';
import {useAnswers, useKept} from '../inboxStore.ts';
import {asking, needsOf, needsPerson, sinceDay, type Need} from '../needs.ts';
import {usePanes} from '../OpenPane.tsx';
import {isSettled, useAsked, useAskedEach} from '../useAsked.ts';
import {ChangeAsked, CloseAsked, type OnPress} from './GoalActs.tsx';
import {isStageWait} from './GoalStages.tsx';
import {Dim, TALL} from './goalParts.tsx';
import {AskCard, useActions, useBoardTruth, useCardGuards} from './Inbox.tsx';

const LINE = '1px solid var(--color-border)';
type Props = {board: Board; token: string; skew: number; askedAt: number; /** The goals with a step of the person that has no card. */ below: string[]; /** To that goal's row, drawn or not. */ onBelow: (goal: string) => void};

/** The lines, and which one is open. A goal's own question is asked for anew only while it is open. */
export function useNeeds(board: Board, token: string) {
  const [open, setOpen] = useState<string>();
  const mine = useAnswers();
  const ids = asking(board);
  const each = useAskedEach<GoalPage>(ids.map(GOAL_PATHS.goal), token, 60_000);
  const needs = needsOf(board, {pages: Object.fromEntries(ids.map((id, at) => [id, each[at]!])), mine, open, isStageWait});
  return {needs, open, setOpen};
}

/** A goal's own question, with the buttons its page has. */
function GoalAsks({need, token, now, onPress}: {onPress: OnPress; need: Need; token: string; now: number}) {
  const path = GOAL_PATHS.goal(need.goal!.id);
  const goal = useAsked<GoalPage>(path, token, 3000);
  if (goal?.change && need.is === 'change') return <ChangeAsked onPress={onPress} key={goal.change.proposal} goal={goal} change={goal.change} token={token} now={now} />;
  if (goal?.closing && need.is === 'close') return <CloseAsked onPress={onPress} key={goal.closing.proposal} goal={goal} closing={goal.closing} token={token} now={now} />;
  return <Dim>{goal ? 'This is answered.' : isSettled(path, token) ? 'The hub did not give this goal. Asking again.' : 'Loading…'}</Dim>;
}

function Act({need, isOpen, onToggle}: {need: Need; isOpen: boolean; onToggle: () => void}) {
  const {isMobile} = useAppShellMobile();
  const size = isMobile ? ('lg' as const) : ('md' as const);
  if (need.is === 'wait') {
    if (need.pr) return <Button size={size} variant="primary" label={`Open PR #${need.pr.number}`} href={need.pr.url} target="_blank" />;
    return <Button size={size} variant="primary" label={need.isStage ? 'Read and answer' : 'Open the goal'} href={goalAddress(need.goal!.id)} />;
  }
  const label = need.is === 'question' ? 'Answer' : 'Read and answer';
  return <Button size={size} variant={isOpen ? 'ghost' : 'primary'} label={isOpen ? 'Close' : label} aria-label={isOpen ? `Close: ${need.ask}` : `${label}: ${need.ask}`} aria-expanded={isOpen} onClick={onToggle} />;
}

export function NeedsYou({needs, open, setOpen, board, token, skew, askedAt, below, onBelow}: Props & ReturnType<typeof useNeeds>) {
  const {isMobile} = useAppShellMobile();
  const kept = useKept().cards;
  const mine = useAnswers();
  const box = useRef<HTMLDivElement>(null);
  const row = (key: string) => box.current?.querySelector<HTMLElement>(`[data-need="${CSS.escape(key)}"]`);
  // The pressed button goes as the card folds: the focus stays on its line, before Undo.
  const actions = useActions(id => requestAnimationFrame(() => row(id)?.focus({preventScroll: true})));
  const paneOf = usePanes(token, needs.length > 0);
  useBoardTruth(board, askedAt);
  useCardGuards();
  const now = Date.now() + skew;
  /** A goal's press on its way or failed, by its line: its card stays drawn. `folded`: failed, then closed. */
  const [presses, setPresses] = useState<Record<string, 'sending' | 'failed' | 'folded' | undefined>>({});
  const put = (key: string, is?: 'sending' | 'failed' | 'folded') => setPresses(was => (was[key] === is ? was : {...was, [key]: is}));
  const gone = Object.keys(presses).find(key => presses[key] && !needs.some(n => n.key === key));
  useLayoutEffect(() => {
    if (gone) put(gone);
  }, [gone]);
  const left = needs.filter(needsPerson).length;
  // Outside the number, as in the Inbox's. While there is one, "Nothing needs you" would be untrue.
  const fresh = board.goals?.counts.proposed ?? 0;
  // So it would be while a goal below waits: the line that leads there stands in its place, with no number.
  const waits = !left && !fresh ? below.length : 0;
  const title = left ? `Needs you: ${left}` : fresh || waits ? null : needs.length ? 'Nothing else needs you' : 'Nothing needs you';

  // The open line went with its answer: the focus that was in it goes to the top, not to nowhere.
  const isThere = needs.some(n => n.key === open);
  useLayoutEffect(() => {
    if (!open || isThere) return;
    setOpen(undefined);
    if (document.activeElement === document.body) box.current?.focus({preventScroll: true});
  }, [open, isThere, setOpen]);

  return (
    <div
      ref={box}
      role="region"
      aria-label="Needs you"
      tabIndex={-1}
      style={{outline: 'none', background: 'var(--color-background-card)', borderInlineStart: `3px solid var(${left ? '--color-text-orange' : fresh || waits ? '--color-border-emphasized' : '--color-text-green'})`, padding: isMobile ? '14px 14px 4px' : '16px 20px 6px'}}
    >
      <div style={{paddingBlockEnd: 10}} aria-live="polite">
        {title && (
          <Heading level={3} accessibilityLevel={2}>
            <span style={{color: left ? 'var(--color-text-orange)' : undefined}}>{title}</span>
          </Heading>
        )}
        {fresh > 0 && (
          <Link href="#goals" type="supporting" color="secondary" hasUnderline style={isMobile ? TALL : undefined}>
            <Text type="supporting" color="secondary">{`${plural(fresh, 'new goal')} ${fresh === 1 ? 'waits' : 'wait'} for your yes`}</Text>
          </Link>
        )}
        {waits > 0 && (
          <Link href="#goals/order" type="supporting" color="secondary" hasUnderline style={isMobile ? TALL : undefined} onClick={event => (event.preventDefault(), onBelow(below[0]!))}>
            <Text type="supporting" color="secondary">{`${plural(waits, 'goal')} below ${waits === 1 ? 'waits' : 'wait'} for you`}</Text>
          </Link>
        )}
      </div>
      {needs.map(need => {
        const isOpen = open === need.key;
        const press = presses[need.key];
        const isNotSent = need.is === 'question' ? need.isNotSent : press === 'failed' || press === 'folded';
        // An answer on its way stays drawn, for Undo, and a goal's press until it is taken, also when the next question is opened.
        const isDrawn = isOpen || !needsPerson(need) || press === 'sending' || press === 'failed';
        const isClosable = isOpen || press === 'failed';
        const toggle = () => {
          if (press === 'failed') put(need.key, 'folded');
          if (isOpen || !isClosable) setOpen(isOpen ? undefined : need.key);
        };
        const isColumn = isMobile && !isDrawn;
        return (
          <div key={need.key} data-need={need.key} tabIndex={-1} style={{outline: 'none', borderBlockStart: LINE, paddingBlock: 12}}>
            <div style={{display: 'flex', flexDirection: isColumn ? 'column' : 'row', gap: isMobile ? 8 : 20, alignItems: isColumn ? 'stretch' : 'center'}}>
              <div style={{flex: 1, minWidth: 0}}>
                {/* The open card has the question as its heading. */}
                {!isDrawn && <Text weight="semibold" display="block" wordBreak="break-word">{need.ask}</Text>}
                {/* Cut by the eye only: a screen reader has the goal's whole words, and its own row shows them. */}
                <Text type="supporting" color="secondary" display="block" maxLines={1}>{[isNotSent && 'not sent', need.since && sinceDay(need.since, now), need.goal?.text ?? 'Work with no goal'].filter(Boolean).join(' · ')}</Text>
              </div>
              {(isClosable || !isDrawn) && <Act need={need} isOpen={isClosable} onToggle={toggle} />}
            </div>
            {isDrawn && (
              <div style={{paddingBlockStart: 12}}>
                {need.is === 'question' ? (
                  <AskCard item={need.item} board={board} token={token} skew={skew} kept={kept[need.key] ?? {}} mine={mine[need.key]} isMarked={false} actions={actions} isPhone={isMobile} paneOf={paneOf} />
                ) : (
                  <GoalAsks need={need} token={token} now={now} onPress={at => put(need.key, at === 'sending' || at === 'failed' ? at : undefined)} />
                )}
              </div>
            )}
          </div>
        );
      })}
    </div>
  );
}

/** From the top to a goal's row: the focus is on the line that opens it. */
export function goToGoal(id: string) {
  requestAnimationFrame(() => {
    const row = document.querySelector<HTMLElement>(`[data-goal="${CSS.escape(id)}"]`);
    row?.scrollIntoView({block: 'start'});
    row?.querySelector('button')?.focus({preventScroll: true});
  });
}

/** From a goal's line to the same thing on top, opened there. */
export function goToNeed(key: string, setOpen: (key: string) => void) {
  setOpen(key);
  requestAnimationFrame(() => {
    const line = document.querySelector<HTMLElement>(`[data-need="${CSS.escape(key)}"]`);
    line?.scrollIntoView({block: 'start'});
    line?.focus({preventScroll: true});
  });
}
