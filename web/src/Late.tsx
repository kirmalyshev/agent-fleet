// The page's side of the late file (#2166): what stands where it is not yet.
import {Button} from '@astryxdesign/core/Button';
import {HStack} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import type {Board, Given} from './board.ts';
import {useLate, type State} from './loadLate.ts';

/** Said in the place of what is on its way. */
export function Loading({what, error}: {what: string; error: State['error']}) {
  return (
    <HStack gap={2} vAlign="center" wrap="wrap" role="status" data-late="">
      <Text type="supporting" color="secondary">
        {error === 'other-build' ? `The hub serves a newer or older page. Reload to see ${what}.` : error ? `${what} did not load. Trying again.` : `Loading ${what}…`}
      </Text>
      {error === 'other-build' && <Button size="sm" label="Reload" onClick={() => location.reload()} />}
    </HStack>
  );
}

/** The Inbox's part of goals, which is in the late file; `count` is what stands in it. */
export function useInboxGoals(board: Board, token: string, skew: number) {
  const {late, error} = useLate(!!board.goals);
  const {goals} = board;
  const proposed = goals?.counts.proposed ?? 0;
  // Decisions that cannot be read are a line in the Inbox too: it is not empty then.
  const failed = !!goals?.decisionsFailed;
  const count = (goals?.waiting.length ?? 0) + (goals?.fresh.length ?? 0) + (goals?.noted.length ?? 0) + proposed + Number(failed);
  return {
    count,
    /** Things on goals that wait for the person. */
    waiting: goals?.waiting.length ?? 0,
    proposed,
    failed,
    sections: !goals || !count ? null : late ? <late.GoalsInbox goals={goals} token={token} now={Date.now() + skew} /> : <Loading what="Goals" error={error} />,
    under: (given: Given) => (given.goal && late ? <late.GivenGoalLine given={given} goal={given.goal} goals={goals!} token={token} /> : null),
  };
}
