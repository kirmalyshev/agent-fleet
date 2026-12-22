import type {Board} from '../board.ts';

/** What the frame hands a tab that has moved to the new design. */
export type TabProps = {title: string; board: Board; filter: string; onFilter: (filter: string) => void; token: string};
