import type {Board} from '../board.ts';

/** What the frame hands a tab. */
export type TabProps = {
  title: string;
  board: Board;
  filter: string;
  onFilter: (filter: string) => void;
  /** Ended tasks older than a week: asked for, sent, and the switch. */
  all: {isAsked: boolean; isShown: boolean; toggle: () => void};
  /** For a tab that asks the hub for more than the board. */
  token: string;
  /** The hub's clock less this one's. */
  skew: number;
  /** When the board's last answered poll began. */
  askedAt: number;
  /** What the address says after the tab's name. */
  card: string | null;
};
