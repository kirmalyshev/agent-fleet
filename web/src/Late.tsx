// The page's side of the late file (#2166): what stands where it is not yet.
import type {ComponentProps as PropsOf, ReactNode} from 'react';
import {Button} from '@astryxdesign/core/Button';
import {Dialog} from '@astryxdesign/core/Dialog';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import type {Board, Given} from './board.ts';
import {useLate, type Late, type State} from './loadLate.ts';

/** Said in the place of what is on its way. */
export function Loading({what, error}: {what: string; error: State['error']}) {
  const What = what[0].toUpperCase() + what.slice(1);
  return (
    <HStack gap={2} vAlign="center" wrap="wrap" role="status" data-late="">
      <Text type="supporting" color="secondary">
        {error === 'other-build' ? `The hub serves a newer or older page. Reload to see ${what}.` : error ? `${What} did not load. Trying again.` : `Loading ${what}…`}
      </Text>
      {error === 'other-build' && <Button size="sm" label="Reload" onClick={() => location.reload()} />}
    </HStack>
  );
}

/** Stands for a window of the late file that was asked for and is not there yet. */
export function Waiting({what, error, onClose, children}: {what: string; error: State['error']; onClose: () => void; children?: ReactNode}) {
  return (
    <Dialog isOpen onOpenChange={is => !is && onClose()} width={640}>
      <VStack gap={3} padding={4}>
        {children}
        <Loading what={what} error={error} />
      </VStack>
    </Dialog>
  );
}

/** A picture over the page; the viewer is in the late file. Opening it asks again for a file that failed. */
export function Picture(props: PropsOf<Late['Lightbox']>) {
  const {late, error} = useLate(!!props.isOpen);
  if (late) return <late.Lightbox {...props} />;
  return props.isOpen ? <Waiting what="the picture" error={error} onClose={() => props.onOpenChange?.(false)} /> : null;
}

/** The Inbox's part of goals, which is in the late file; `count` is what stands in it. */
export function useInboxGoals(board: Board, token: string, skew: number) {
  const {late, error} = useLate(!!board.goals);
  const {goals} = board;
  const proposed = goals?.counts.proposed ?? 0;
  const unanswered = goals?.unanswered?.length ?? 0;
  // Decisions that cannot be read are a line in the Inbox too: it is not empty then.
  const failed = !!goals?.decisionsFailed;
  const count = (goals?.waiting.length ?? 0) + (goals?.fresh.length ?? 0) + (goals?.noted.length ?? 0) + proposed + unanswered + Number(failed);
  return {
    count,
    /** Things on goals that wait for the person. */
    waiting: goals?.waiting.length ?? 0,
    proposed,
    unanswered,
    failed,
    sections: !goals || !count ? null : late ? <late.GoalsInbox goals={goals} token={token} now={Date.now() + skew} /> : <Loading what="Goals" error={error} />,
    /** What agents propose, at the end of the Inbox and outside its number. */
    suggested: goals?.suggested && late ? <late.Suggested suggested={goals.suggested} writes={goals.writes} token={token} now={Date.now() + skew} /> : null,
    /** A card for each proposed goal, among the questions. */
    cards: goals && late ? <late.NewGoals goals={goals} board={board} token={token} now={Date.now() + skew} /> : null,
    /** One of the coordinator's unanswered questions, opened from its line on a phone. */
    notice: goals && late ? (id: string) => <late.NewGoals goals={{...goals, proposed: [], unanswered: goals.unanswered?.filter(u => u.id === id)}} board={board} token={token} now={Date.now() + skew} /> : null,
    under: (given: Given) => (given.goal && late ? <late.GivenGoalLine given={given} goal={given.goal} goals={goals!} token={token} /> : null),
  };
}
