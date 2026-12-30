// "Order of projects" (#2823): what waits for a turn goes by it.
import {useState} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {Icon} from '@astryxdesign/core/Icon';
import {HStack} from '@astryxdesign/core/Layout';
import {List, ListItem} from '@astryxdesign/core/List';
import {Text} from '@astryxdesign/core/Text';
import {ChevronDown, ChevronUp} from 'lucide-react';
import {Failed, Foot, Note, usePress, Window} from './GoalActs.tsx';

function OrderWindow({order, token, onClose}: {order: string[]; token: string; onClose: () => void}) {
  const {isMobile} = useAppShellMobile();
  // It stands on the projects it was opened with: a press for others is refused.
  const [names, setNames] = useState(order);
  const press = usePress(token);
  const move = (from: number, by: -1 | 1) => {
    const next = [...names];
    next.splice(from + by, 0, ...next.splice(from, 1));
    setNames(next);
  };
  const size = isMobile ? ('md' as const) : ('sm' as const);
  return (
    <Window
      title="Order of projects"
      onClose={onClose}
      foot={<><Failed press={press} again={false} /><Foot onClose={onClose} press={press} label="Save" onPress={() => void press.send({do: 'order', projects: names}, onClose)} /><Note>What waits for a turn goes by this order. Running work is not stopped.</Note></>}>
      <Card padding={0}>
        <List hasDividers density="balanced">
          {names.map((name, i) => (
            <ListItem
              key={name}
              label={<Text weight="semibold" wordBreak="break-word">{`${i + 1}. ${name}`}</Text>}
              endContent={
                <HStack gap={1}>
                  <Button size={size} variant="secondary" isIconOnly label={`Move ${name} up`} icon={<Icon icon={ChevronUp} />} isDisabled={i === 0} onClick={() => move(i, -1)} />
                  <Button size={size} variant="secondary" isIconOnly label={`Move ${name} down`} icon={<Icon icon={ChevronDown} />} isDisabled={i === names.length - 1} onClick={() => move(i, 1)} />
                </HStack>
              }
            />
          ))}
        </List>
      </Card>
    </Window>
  );
}

export function OrderOfProjects({order, token}: {order: string[]; token: string}) {
  const {isMobile} = useAppShellMobile();
  const [isOpen, setOpen] = useState(false);
  return (
    <>
      <Button size={isMobile ? 'lg' : 'md'} variant="secondary" label="Order of projects" onClick={() => setOpen(true)} />
      {isOpen && <OrderWindow order={order} token={token} onClose={() => setOpen(false)} />}
    </>
  );
}
