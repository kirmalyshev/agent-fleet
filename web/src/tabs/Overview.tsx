// The boxes at the top of the Stats tab (#2725): what use the fleet was, seen at once. The words
// and sums are in `overview.ts`.
import {Card} from '@astryxdesign/core/Card';
import {useMediaQuery} from '@astryxdesign/core/hooks';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import {Info} from 'lucide-react';
import type {HTMLAttributes} from 'react';
import type {Box, Overview} from '../overview.ts';
import {BARE, TipBox, useTip, type Point} from './chart.tsx';

function BoxCard({box, narrow, tight, point}: {box: Box; narrow: boolean; tight: boolean; point: Point}) {
  const tip = box.how && point(box.how.title, box.how.facts);
  // The pointer over any part of the box shows how it is counted; a key or a finger takes the sign.
  const over = tip && ({onPointerMove: tip.onPointerMove, onPointerLeave: tip.onPointerLeave} as Pick<HTMLAttributes<HTMLDivElement>, 'onPointerMove' | 'onPointerLeave'>);
  const hit = narrow ? 44 : 36;
  return (
    <div role="group" aria-label={box.name} style={{position: 'relative', display: 'grid', minWidth: 0}} {...over}>
      <Card padding={narrow ? 3 : 5}>
        <VStack gap={1}>
          <div style={{paddingInlineEnd: tip ? 24 : 0}}><Text color="secondary">{box.name}</Text></div>
          <div style={{display: 'flex', flexWrap: 'wrap', alignItems: 'baseline', columnGap: 6}}>
            {box.about && <Text type={tight ? 'body' : 'large'} weight="bold">{box.about}</Text>}
            <span style={{fontSize: narrow ? 40 : tight ? 48 : 56, fontWeight: 700, lineHeight: 1.05, letterSpacing: '-.03em', fontVariantNumeric: 'tabular-nums'}}>{box.big}</span>
            <Text type={tight ? 'body' : 'large'} weight="bold">{box.unit}</Text>
          </div>
          {box.small && <Text type={tight ? 'supporting' : 'body'} color="secondary">{box.small}</Text>}
        </VStack>
      </Card>
      {tip && (
        <button type="button" aria-label={`${box.name}: how we count this`} {...tip}
          style={{...BARE, position: 'absolute', top: narrow ? 0 : 8, right: narrow ? 0 : 8, width: hit, height: hit, display: 'grid', placeItems: 'center', color: 'var(--color-text-secondary)', cursor: 'pointer'}}>
          <Info size={16} aria-hidden="true" />
        </button>
      )}
    </div>
  );
}

export function OverviewBoxes({overview: {boxes, row}}: {overview: Overview}) {
  const {tip, point} = useTip();
  const narrow = useMediaQuery('(max-width: 640px)');
  // Three boxes beside the menu: smaller words keep each on its line.
  const tight = useMediaQuery('(max-width: 1360px)');
  if (!boxes.length && !row.length) return <Text color="secondary">Nothing yet. The first finished task will stand here.</Text>;
  const columns = Math.max(1, Math.min(boxes.length, narrow ? 2 : 3));
  return (
    <VStack gap={3}>
      {boxes.length > 0 && (
        <div style={{display: 'grid', gridTemplateColumns: `repeat(${columns}, minmax(0, 1fr))`, gridAutoRows: '1fr', gap: narrow ? 8 : 12}}>
          {boxes.map(box => <BoxCard key={box.name} box={box} narrow={narrow} tight={tight} point={point} />)}
        </div>
      )}
      {row.length > 0 && (
        <HStack gap={narrow ? 4 : 6} wrap="wrap" style={{rowGap: 4, paddingInline: narrow ? 12 : 20}}>
          {row.map(text => <Text key={text} type={narrow ? 'supporting' : 'body'} color="secondary" hasTabularNumbers>{text}</Text>)}
        </HStack>
      )}
      {tip && <TipBox tip={tip} />}
    </VStack>
  );
}
