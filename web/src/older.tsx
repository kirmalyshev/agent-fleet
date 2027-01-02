import {Banner} from '@astryxdesign/core/Banner';
import {Button} from '@astryxdesign/core/Button';
import {Spinner} from '@astryxdesign/core/Spinner';
import {createContext, useContext, useEffect} from 'react';

/** The finished tasks of days 2 to 7, which the first board leaves out (#2405). */
export type Older = {isHere: boolean; /** Why the last ask for them failed. */ error: string | null; want: () => void; retry: () => void};
export const OlderContext = createContext<Older>({isHere: true, error: null, want: () => {}, retry: () => {}});

/** Asks for them while `isNeeded`; once asked for they stay for as long as the page lives. */
export function useOlder(isNeeded: boolean): Older {
  const older = useContext(OlderContext);
  const {isHere, want} = older;
  useEffect(() => {
    if (isNeeded && !isHere) want();
  }, [isNeeded, isHere, want]);
  return older;
}

/** In the place of what waits for them: that they come, or that they could not be fetched. */
export function OlderWait({older}: {older: Older}) {
  return older.error ? (
    <Banner status="error" title="Older finished tasks could not be fetched." endContent={<Button size="sm" variant="primary" label="Try again" onClick={older.retry} />} />
  ) : (
    <Spinner aria-label="Fetching older finished tasks" />
  );
}
