import {VStack} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import type {Finding} from './board.ts';
import {findingPlain, home} from './findings.ts';
import {Name} from './Name.tsx';
import {PlainWords} from './PlainWords.tsx';

/** Under a finding's red bar: what happens next, who handles it, and about whom. */
export function FindingWords({finding: {kind, subject}}: {finding: Finding}) {
  const {who, next} = findingPlain(kind);
  return (
    <VStack gap={2}>
      <Text>
        <PlainWords text={next} />
      </Text>
      {/* A bug has its button beside it: nobody "handles" it. */}
      {who && kind !== 'bug' && <Text type="supporting">Handled by {who}.</Text>}
      <Name>{home(subject)}</Name>
    </VStack>
  );
}
