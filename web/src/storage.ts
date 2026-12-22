/** The keys the page shares with the board at `/`, so signing in to one signs in to both. */
export const TOKEN = 'agent-fleet-token';
export const LAST_TAB = 'agent-fleet-token-tab';
export const APPEARANCE = 'agent-fleet-appearance';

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
