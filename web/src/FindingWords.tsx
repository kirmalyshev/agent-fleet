import {VStack} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import type {Board, Finding} from './board.ts';
import {findingPlain} from './findings.ts';
import {PlainWords} from './PlainWords.tsx';
import {Subject} from './tabs/Subject.tsx';

/** Under a finding's red bar: what happens next, who handles it, and about whom. */
export function FindingWords({finding: {kind, subject}, state}: {finding: Finding; state: Board['state']}) {
  const {who, next} = findingPlain(kind);
  return (
    <VStack gap={2}>
      <Text>
        <PlainWords text={next} />
      </Text>
      {/* A bug has its button beside it: nobody "handles" it. */}
      {who && kind !== 'bug' && <Text type="supporting">Handled by {who}.</Text>}
      <Subject subject={subject} state={state} />
    </VStack>
  );
}
