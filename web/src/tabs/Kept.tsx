// The Worktrees tab's "Not removed" block (#1716): what the disk sweeps kept, in three lists.
// Only the first asks anything of the operator, and nothing here is a button that removes.
import {useState} from 'react';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {Collapsible} from '@astryxdesign/core/Collapsible';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Heading, Text} from '@astryxdesign/core/Text';
import {CommandBlock} from '../CommandBlock.tsx';
import {age} from '../board.ts';
import {matches} from '../findings.ts';
import {plural, type Fleet} from '../fleet.ts';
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

/** One of the operator's: path, reason and size; the commands are built only while it is open. */
function Yours({item, now}: {item: Item; now: number}) {
  const [isOpen, setOpen] = useState(false);
  return (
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

export function KeptList({kept, fleet, filter}: {kept: Kept[]; fleet: Fleet; filter: string}) {
  const now = Date.now();
  const items = keptItems(kept, fleet, now).filter(i => matches(filter, i.path, i.host, i.why));
  if (!items.length) return null;
  const of = (where: Item['where']) => items.filter(i => i.where === where);
  const yours = of('yours');
  const lines = (where: Item['where']) => byReason(of(where)).map(reason => <Line key={reason.why} reason={reason} now={now} />);
  return (
    <VStack gap={3} data-not-removed="">
      <VStack gap={0.5}>
        <Heading level={2}>Not removed</Heading>
        <Dim>{`What cleanup left on the disks: ${plural(items.length, 'path')}.`}</Dim>
        {atCap(kept) && <Dim>{`The hub holds ${HELD} paths a host and one is at that, so this list may be short of some.`}</Dim>}
      </VStack>
      <List title="Only you can decide" note="Work that may exist nowhere else, and no agent is on it." items={yours}>
        <Rows items={yours} page={FIRST}>{item => <Yours item={item} now={now} />}</Rows>
      </List>
      <List title="The fleet removes it by itself later" note="Nothing to do." items={of('later')}>{lines('later')}</List>
      <List title="The fleet does not touch it" note="Nothing says these go by themselves." items={of('left')}>{lines('left')}</List>
    </VStack>
  );
}
