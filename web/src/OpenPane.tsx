// "Open pane" (#1465): from a question or a card to the Panes tab, where the hub has a terminal
// for that agent.
import {useCallback} from 'react';
import {Button} from '@astryxdesign/core/Button';
import {HStack} from '@astryxdesign/core/Layout';
import {paneAddress, type Seat} from './panes.ts';
import {useAsked} from './useAsked.ts';

/** Seats change rarely; the Panes tab asks often and shares what it hears. */
const SEATS_MS = 30_000;

/** Where an agent's pane is, or `null`. With nothing to link, the hub is not asked. */
export function usePanes(token: string, isWanted: boolean): (agent: string) => string | null {
  const answer = useAsked<{panes: Seat[]}>('/board/panes', token, SEATS_MS, isWanted);
  return useCallback((agent: string) => paneAddress(answer?.panes ?? [], agent), [answer]);
}

export function OpenPane({to, isFinger}: {to: string | null; isFinger?: boolean}) {
  if (!to) return null;
  return (
    <HStack>
      <Button size="sm" variant="ghost" label="Open pane" href={to} style={isFinger ? {height: 44} : undefined} />
    </HStack>
  );
}
