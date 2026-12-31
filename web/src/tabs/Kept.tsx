// The Worktrees tab's kept paths (#1716): above the trees what a person has to see, under them what
// is kept on purpose. Nothing here is a button that removes.
import {useState} from 'react';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {Collapsible} from '@astryxdesign/core/Collapsible';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {Heading, Text} from '@astryxdesign/core/Text';
import {CommandBlock} from '../CommandBlock.tsx';
import {AgentLink} from '../agentLink.tsx';
import {age} from '../board.ts';
import {matches, shortId} from '../findings.ts';
import {goalAddress, headed} from '../goalsView.ts';
import type {Fleet} from '../fleet.ts';
import {size} from '../freed.ts';
import {atCap, byReason, HELD, keptItems, total, type Item, type Kept, type Reason} from '../kept.ts';
import {Path} from './marks.tsx';
import {Dim} from './Sheet.tsx';

/** How many rows a list shows before it is asked for more. */
const PAGE = 20;
/** The operator's list shows fewer at first: the trees are under this block. */
const FIRST = 5;

/** "10.9 GB", and how many of unknown size are not in it. */
const sized = ({bytes, unknown}: {bytes: number; unknown: number}, count: number) =>
  unknown === count ? 'size unknown' : `${size(bytes)}${unknown ? ` and ${unknown} of unknown size` : ''}`;

const Size = ({item}: {item: Item}) => (
  <StackItem style={{flexShrink: 0, whiteSpace: 'nowrap'}}>
    <Text hasTabularNumbers>{item.bytes === undefined ? 'size unknown' : size(item.bytes)}</Text>
  </StackItem>
);

// Of many files in one record, none is known to have stayed that long.
const Age = ({item, now}: {item: Item; now: number}) => (
  <Dim>{`${item.host} · ${item.count ? `${item.count} small files and folders` : `kept at least ${age(now - Date.parse(item.since))}`}`}</Dim>
);

const Row = ({item, now}: {item: Item; now: number}) => (
  <VStack gap={1}>
    <HStack gap={3} vAlign="start">
      <StackItem size="fill" style={{minWidth: 0}}>
        <Path path={item.path} />
      </StackItem>
      <Size item={item} />
    </HStack>
    <Age item={item} now={now} />
  </VStack>
);

/** Where an item came from and what goes with it: what a person needs to decide. */
const From = ({item}: {item: Item}) => (
  <VStack gap={0.5}>
    <Text type="supporting">
      {'Last agent: '}
      {item.agent ? <AgentLink agent={item.agent} type="supporting" /> : 'no record'}
      {item.was ? ` (then ${shortId(item.was)})` : ''}
    </Text>
    <Text type="supporting" wordBreak="break-word">
      {'Goal: '}
      {item.goal ? <Link type="supporting" hasUnderline href={goalAddress(item.goal.id)}>{headed(item.goal.text).head}</Link> : 'no record'}
    </Text>
    <Text type="supporting" wordBreak="break-word">{item.lost}</Text>
  </VStack>
);

/** One of the operator's: path, reason and size; the commands are built only while it is open. */
function Yours({item, now}: {item: Item; now: number}) {
  const [isOpen, setOpen] = useState(false);
  return (
    <VStack gap={1}>
    <Collapsible
      isOpen={isOpen}
      onOpenChange={setOpen}
      trigger={
        <HStack gap={3} vAlign="start">
          <StackItem size="fill" style={{minWidth: 0}}>
            <VStack gap={0.5} hAlign="start">
              <Path path={item.path} />
              <Text>{item.why}</Text>
            </VStack>
          </StackItem>
          <Size item={item} />
        </HStack>
      }>
      {isOpen && (
        <VStack gap={1}>
          <Age item={item} now={now} />
          {item.look && <CommandBlock of={{machine: item.host, command: item.look}} />}
          {item.canDecide && (
            <>
              <Dim>Or commit and push; or retire the tree, keeping the changes as a patch (stash) or dropping them (delete):</Dim>
              <CommandBlock of={{machine: item.host, command: `agent-fleet retire --worktree '${item.path.replaceAll("'", `'\\''`)}' --decide stash`}} />
            </>
          )}
        </VStack>
      )}
    </Collapsible>
    <From item={item} />
    </VStack>
  );
}

/** `page` rows, and a button for the next. */
function Rows({items, page = PAGE, children}: {items: Item[]; page?: number; children: (item: Item) => React.ReactNode}) {
  const [shown, setShown] = useState(page);
  return (
    <VStack gap={3}>
      {items.slice(0, shown).map(item => <div key={item.key} data-kept="">{children(item)}</div>)}
      {items.length > shown && (
        <HStack>
          <Button label={`Show ${Math.min(PAGE, items.length - shown)} more of ${items.length - shown}`} size="sm" variant="secondary" onClick={() => setShown(shown + PAGE)} />
        </HStack>
      )}
    </VStack>
  );
}

/** A reason on one line; its paths are built only while it is open. */
function Line({reason, now}: {reason: Reason; now: number}) {
  const [isOpen, setOpen] = useState(false);
  return (
    <Collapsible
      isOpen={isOpen}
      onOpenChange={setOpen}
      trigger={
        <VStack gap={0.5} hAlign="start">
          <Text weight="semibold" wordBreak="break-word">{`${reason.why}: ${reason.count}, ${sized(reason, reason.items.length)}`}</Text>
          <Dim>{reason.waits}</Dim>
        </VStack>
      }>
      {isOpen && <Rows items={reason.items}>{item => <Row item={item} now={now} />}</Rows>}
    </Collapsible>
  );
}

const List = ({title, note, items, children}: {title: string; note: string; items: Item[]; children: React.ReactNode}) =>
  items.length > 0 && (
    <Card>
      <VStack gap={3}>
        <VStack gap={0.5}>
          <Heading level={3}>{`${title} · ${items.length}`}</Heading>
          <Dim>{`${sized(total(items), items.length)}. ${note}`}</Dim>
        </VStack>
        {children}
      </VStack>
    </Card>
  );

const lines = (items: Item[], now: number) => byReason(items).map(reason => <Line key={reason.why} reason={reason} now={now} />);

/** What the sweeps kept, filtered: what a person has to see, and what is kept on purpose. */
const shownOf = (kept: Kept[], fleet: Fleet, filter: string, now: number) =>
  keptItems(kept, fleet, now).filter(i => matches(filter, i.path, i.host, i.why));

/** Above the trees: what only the operator can decide, and what the fleet tried and could not. */
export function KeptList({kept, fleet, filter}: {kept: Kept[]; fleet: Fleet; filter: string}) {
  const now = Date.now();
  const items = shownOf(kept, fleet, filter, now);
  const yours = items.filter(i => i.where === 'yours');
  const failed = items.filter(i => i.where !== 'yours' && !i.isOnPurpose);
  if (!yours.length && !failed.length) return null;
  return (
    <VStack gap={3} data-not-removed="">
      <VStack gap={0.5}>
        <Heading level={2}>Not removed</Heading>
        {atCap(kept) && <Dim>{`The hub holds ${HELD} paths a host and one is at that, so this list may be short of some.`}</Dim>}
      </VStack>
      <List title="Only you can decide" note="Work that may exist nowhere else, and no agent is on it." items={yours}>
        <Rows items={yours} page={FIRST}>{item => <Yours item={item} now={now} />}</Rows>
      </List>
      <List title="The fleet could not remove it" note="Each reason says what comes next." items={failed}>{lines(failed, now)}</List>
    </VStack>
  );
}

/** Under the trees, folded: nothing here is work for anyone. */
export function KeptOnPurpose({kept, fleet, filter}: {kept: Kept[]; fleet: Fleet; filter: string}) {
  const [isOpen, setOpen] = useState(false);
  const now = Date.now();
  const items = shownOf(kept, fleet, filter, now).filter(i => i.where !== 'yours' && i.isOnPurpose);
  if (!items.length) return null;
  const of = (where: Item['where']) => items.filter(i => i.where === where);
  return (
    <VStack gap={3} data-not-removed="">
      <Collapsible isOpen={isOpen} onOpenChange={setOpen} trigger={<Text weight="semibold">{`${items.length} kept on purpose`}</Text>}>
        {isOpen && (
          <VStack gap={3} paddingBlockStart={2}>
            <List title="The fleet removes it by itself later" note="Nothing to do." items={of('later')}>{lines(of('later'), now)}</List>
            <List title="The fleet does not touch it" note="Nothing says these go by themselves." items={of('left')}>{lines(of('left'), now)}</List>
          </VStack>
        )}
      </Collapsible>
    </VStack>
  );
}
