/** The keys kept in this browser, under the names the board has always used. */
export const TOKEN = 'agent-fleet-token';
export const LAST_TAB = 'agent-fleet-token-tab';
export const APPEARANCE = 'agent-fleet-appearance';
export const TALK_SEEN = 'agent-fleet-talk-seen';
export const MENU = 'agent-fleet-menu';
/** The leads whose teams a person opened (#1718). */
export const TEAMS = 'agent-fleet-teams';



/** localStorage, or nothing where the browser refuses it: a choice then lasts until a reload. */
export function load(key: string): string | null {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}

export function save(key: string, value: string | null) {
  try {
    if (value === null) localStorage.removeItem(key);
    else localStorage.setItem(key, value);
  } catch {
    // As above.
  }
}
/** The period of the Stats tab, for both its cards. */
export const STATS_PERIOD = 'agent-fleet-stats-period';
