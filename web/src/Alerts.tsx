import {Banner} from '@astryxdesign/core/Banner';
import {VStack} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import type {Tab} from './address.ts';
import {age, type Board} from './board.ts';
import {boardAlerts, shortId, waitsFor} from './findings.ts';
import {FindingWords} from './FindingWords.tsx';

/** The bars above a tab: what waits for a person, then the findings a person must act on. */
export function Alerts({board, tab}: {board: Board; tab: Tab}) {
  const alerts = boardAlerts(board, tab);
  if (!alerts.length) return null;
  return (
    <VStack gap={3}>
      {alerts.map((alert, index) =>
        alert.wait ? (
          <Banner
            key={index}
            status="warning"
            title={`Waiting for ${waitsFor(board.state, alert.by)}: ${shortId(alert.who)}${alert.since ? `, ${age(Date.now() - Date.parse(alert.since))}` : ''}`}
            description={
              <Text display="block" textWrap="wrap" wordBreak="break-word">
                {alert.text}
              </Text>
            }
          />
        ) : (
          <Banner
            key={index}
            status="error"
            title={`${alert.kind}: ${alert.detail}`}
            description={<FindingWords finding={alert} />}
          />
        ),
      )}
    </VStack>
  );
}
