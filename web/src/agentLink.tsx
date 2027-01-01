// Where an agent's name leads (#2918), decided here and nowhere else: to its pane where the hub has
// a terminal for it, else to its row in Agents; a name of an agent that is not up stays text.
import {createContext, useCallback, useContext, useEffect, useMemo, useState, type CSSProperties, type ReactNode} from 'react';
import {Link} from '@astryxdesign/core/Link';
import {Text} from '@astryxdesign/core/Text';
import type {Board} from './board.ts';
import {shortId} from './findings.ts';
import {usePanes} from './OpenPane.tsx';

export const agentAddress = (id: string) => `#agents/${encodeURIComponent(id)}`;

type To = {pane: (agent: string) => string | null; row: (agent: string) => string | null; want: () => void; runsOn: (agent: string) => string | undefined};
const Where = createContext<To>({pane: () => null, row: () => null, want: () => {}, runsOn: () => undefined});

export function AgentLinks({board, token, children}: {board: Board | null; token: string; children: ReactNode}) {
  const agents = board?.state.agents;
  // The hub is asked for the panes once a name is drawn.
  const [isWanted, setWanted] = useState(false);
  const want = useCallback(() => setWanted(true), []);
  const pane = usePanes(token, isWanted);
  const row = useCallback((agent: string) => (agents && agent in agents ? agentAddress(agent) : null), [agents]);
  const lines = board?.running_on;
  const runsOn = useCallback((agent: string) => lines?.[agent], [lines]);
  const to = useMemo(() => ({pane, row, want, runsOn}), [pane, row, want, runsOn]);
  return <Where value={to}>{children}</Where>;
}

/**
 * An agent's name. `name`: said in place of the short one. `isHere`: it stands in the agent's own
 * row, so only its pane is somewhere else.
 */
export function AgentLink({agent, name, isHere, type = 'code', color, weight, style}: {agent: string; name?: string; isHere?: boolean; type?: 'code' | 'supporting'; color?: 'primary' | 'secondary'; weight?: 'semibold'; /** Of the press, where it is one. */ style?: CSSProperties}) {
  const {pane, row, want} = useContext(Where);
  useEffect(want, [want]);
  const to = pane(agent) ?? (isHere ? null : row(agent));
  const text = <Text type={type} color={color} weight={weight} wordBreak="break-word">{name ?? shortId(agent)}</Text>;
  // A row of a tree or a table opens on a press of its own: the name's press is the name's.
  return to ? <Link href={to} hasUnderline style={style} onClick={event => event.stopPropagation()}>{text}</Link> : text;
}

export const useRunsOn = (agent: string) => useContext(Where).runsOn(agent);

/** The same line in a sentence that names the agent. */
function RunsAfter({agent}: {agent: string}) {
  const line = useRunsOn(agent);
  return line ? ` (${line})` : null;
}

/** Under an agent's name: its program and model (#3258). */
export function RunsOn({agent}: {agent: string}) {
  const line = useRunsOn(agent);
  return line ? <Text type="supporting" color="secondary" display="block" wordBreak="break-word">{line}</Text> : null;
}

/** Names beside each other, with commas. */
export const AgentLinksList = ({agents, type, color, withRuns}: {agents: string[]; type?: 'code' | 'supporting'; color?: 'primary' | 'secondary'; withRuns?: boolean}) =>
  agents.map((agent, i) => (
    <span key={agent}>
      {i > 0 && ', '}
      <AgentLink agent={agent} type={type} color={color} />
      {withRuns && <RunsAfter agent={agent} />}
    </span>
  ));
