import {Banner} from '@astryxdesign/core/Banner';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import type {Tab} from './address.ts';
import {age, type Board} from './board.ts';
import {boardWaits, fleetAlarm, shortId, waitsFor} from './findings.ts';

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
          <Button label="Open" variant="secondary" size="sm" href="#findings" />
        </StackItem>
      </HStack>
    </Card>
  );
}

/** The bars above a tab: what waits for a person, then the fleet's alarm. The Inbox draws its alarm itself, above its questions. */
export function Alerts({board, tab}: {board: Board; tab: Tab}) {
  const waits = boardWaits(board, tab);
  if (tab === 'inbox' || (!waits.length && !fleetAlarm(board.findings, tab))) return null;
  return (
    <VStack gap={3}>
      {waits.map((wait, index) => (
        <Banner
          key={index}
          status="warning"
          title={`Waiting for ${waitsFor(board.state, wait.by)}: ${shortId(wait.who)}${wait.since ? `, ${age(Date.now() - Date.parse(wait.since))}` : ''}`}
          description={
            <Text display="block" textWrap="wrap" wordBreak="break-word">
              {wait.text}
            </Text>
          }
        />
      ))}
      <FleetAlarm board={board} tab={tab} />
    </VStack>
  );
}
