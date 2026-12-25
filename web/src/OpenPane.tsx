// "Open pane" (#1465): from a question or a card to the Panes tab, where the hub has a terminal
// for that agent.
import {useCallback} from 'react';
import {Link} from '@astryxdesign/core/Link';
import {paneAddress, type Seat} from './panes.ts';
import {useAsked} from './useAsked.ts';

/** Seats change rarely; the Panes tab asks often and shares what it hears. */
const SEATS_MS = 30_000;

/** Where an agent's pane is, or `null`. With nothing to link, the hub is not asked. */
export function usePanes(token: string, isWanted: boolean): (agent: string) => string | null {
  const answer = useAsked<{panes: Seat[]}>('/board/panes', token, SEATS_MS, isWanted);
  return useCallback((agent: string) => paneAddress(answer?.panes ?? [], agent), [answer]);
}

/** A link and not a button: its words stand where the card's text does, with no padding of its own. */
export function OpenPane({to, isFinger}: {to: string | null; isFinger?: boolean}) {
  if (!to) return null;
  return (
    <Link href={to} type="supporting" style={{alignSelf: 'flex-start', whiteSpace: 'nowrap', ...(isFinger && {display: 'inline-flex', alignItems: 'center', minHeight: 44})}}>
      Open pane
    </Link>
  );
}
