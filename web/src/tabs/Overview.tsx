// The boxes at the top of the Stats tab (#2725): what use the fleet was, seen at once. The words
// and sums are in `overview.ts`.
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {useMediaQuery} from '@astryxdesign/core/hooks';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {Heading, Text} from '@astryxdesign/core/Text';
import {VisuallyHidden} from '@astryxdesign/core/VisuallyHidden';
import {Info} from 'lucide-react';
import type {HTMLAttributes} from 'react';
import type {Finding} from '../board.ts';
import {findingsSummary} from '../findings.ts';
import {longDay, type Box, type Overview} from '../overview.ts';
import {TipBox, useTip, type Point} from './chart.tsx';

/** `go`: what a press on it opens; absent where its list is not on the page. */
function BoxCard({box, narrow, tight, point, go}: {box: Box; narrow: boolean; tight: boolean; point: Point; go?: () => void}) {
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
      {/* The whole box is the link, under the sign. */}
      {go && <Link href="#stats" onClick={event => { event.preventDefault(); go(); }} style={{position: 'absolute', inset: 0}}><VisuallyHidden>{`${box.name}: show them by name`}</VisuallyHidden></Link>}
      {tip && (
        <Button label={`${box.name}: how we count this`} isIconOnly variant="ghost" icon={<Info size={16} aria-hidden="true" />} {...tip}
          style={{position: 'absolute', top: narrow ? 0 : 8, right: narrow ? 0 : 8, width: hit, height: hit}} />
      )}
    </div>
  );
}

/** `places`: what is on the page to lead to; `go` leads there. */
export function OverviewBoxes({overview: {boxes, row}, since, findings, places, go}: {overview: Overview; /** The first day of the log. */ since?: string | null; findings: Finding[]; places: Set<string>; go: (to: string) => void}) {
  const {tip, point} = useTip();
  const narrow = useMediaQuery('(max-width: 640px)');
  // Three boxes beside the menu: smaller words keep each on its line.
  const tight = useMediaQuery('(max-width: 1360px)');
  if (!boxes.length && !row.length) {
    return (
      <VStack gap={3}>
        <Card padding={narrow ? 4 : 6}>
          <VStack gap={1}>
            <Heading level={3} accessibilityLevel={2}>Nothing yet</Heading>
            <Text color="secondary">{`${since ? `Counting since ${longDay(since)}. ` : ''}The first finished task will stand here.`}</Text>
          </VStack>
        </Card>
        {findings.length > 0 && <Text>{findingsSummary(findings)} <Link href="#findings" hasUnderline>See it in Findings</Link></Text>}
      </VStack>
    );
  }
  const columns = Math.max(1, Math.min(boxes.length, narrow ? 2 : 3));
  return (
    <VStack gap={3}>
      {boxes.length > 0 && (
        <div style={{display: 'grid', gridTemplateColumns: `repeat(${columns}, minmax(0, 1fr))`, gridAutoRows: '1fr', gap: narrow ? 8 : 12}}>
          {boxes.map(box => <BoxCard key={box.name} box={box} narrow={narrow} tight={tight} point={point} go={places.has(box.to) ? () => go(box.to) : undefined} />)}
        </div>
      )}
      {row.length > 0 && (
        <HStack gap={narrow ? 4 : 6} wrap="wrap" vAlign="center" style={{rowGap: narrow ? 0 : 4, paddingInline: narrow ? 12 : 20}}>
          {/* On a phone a link is as high as a finger: so is each line then, whatever stands in it. */}
          {row.map(({text, to}) => {
            const words = <Text key={text} type={narrow ? 'supporting' : 'body'} color="secondary" hasTabularNumbers>{text}</Text>;
            return to && places.has(to)
              ? <Link key={text} href="#stats" hasUnderline onClick={event => { event.preventDefault(); go(to); }} style={narrow ? {display: 'inline-flex', alignItems: 'center', minHeight: 44} : undefined}>{words}</Link>
              : narrow ? <span key={text} style={{display: 'inline-flex', alignItems: 'center', minHeight: 44}}>{words}</span> : words;
          })}
        </HStack>
      )}
      {tip && <TipBox tip={tip} />}
    </VStack>
  );
}
