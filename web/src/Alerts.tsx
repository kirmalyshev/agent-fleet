import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {Link} from '@astryxdesign/core/Link';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import type {Tab} from './address.ts';
import {age, type Board} from './board.ts';
import {boardWaits, fleetAlarm, shortId} from './findings.ts';
import {usePanes} from './OpenPane.tsx';

/** The fleet's own alarm, one line with the way to the Findings tab. */
export function FleetAlarm({board, tab}: {board: Board; tab: Tab}) {
  const alarm = fleetAlarm(board.findings, tab);
  if (!alarm) return null;
  return (
    <Card variant="red" padding={3}>
      <HStack gap={3} vAlign="center">
        <StackItem size="fill" style={{minWidth: 0}}>
          <Text display="block" wordBreak="break-word">
            <Text weight="semibold">{alarm.found}</Text>
            {alarm.then && ` ${alarm.then}`}
          </Text>
        </StackItem>
        <StackItem style={{flexShrink: 0}}>
          <Button label="Open" variant="secondary" size="sm" href={alarm.to} />
        </StackItem>
      </HStack>
    </Card>
  );
}

/** The bars above a tab: who waits for the person, a line each, then the fleet's alarm. The Inbox draws its alarm itself, above its questions. */
export function Alerts({board, tab, token}: {board: Board; tab: Tab; token: string}) {
  const waits = boardWaits(board, tab);
  const paneOf = usePanes(token, waits.length > 0);
  if (tab === 'inbox' || (!waits.length && !fleetAlarm(board.findings, tab))) return null;
  return (
    <VStack gap={3}>
      {waits.map((wait, index) => {
        const pane = paneOf(wait.who);
        const name = shortId(wait.who);
        return (
          <Card key={index} variant="yellow" padding={3}>
            <Text display="block" maxLines={1} wordBreak="break-word">
              <Text weight="semibold">Waiting for you: </Text>
              {pane ? <Link href={pane} type="inherit" hasUnderline>{name}</Link> : name}
              {`${wait.since ? `, ${age(Date.now() - Date.parse(wait.since))}` : ''} · ${wait.text}`}
            </Text>
          </Card>
        );
      })}
      <FleetAlarm board={board} tab={tab} />
    </VStack>
  );
}
