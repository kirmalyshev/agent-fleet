// Enter pressed in a pane's terminal while a file uploads (#2093): it waits for the file's path,
// and what is typed after it waits behind it. No DOM here.
import type {Input} from './panes.ts';

/** `waits`: the files the held Enter goes after. `queue`: that Enter, then what was typed since. */
export type Held = {waits: string[]; queue: Input[]} | null;

const isEnter = (input: Input) => input.type === 'text' && input.text === '\r';
/** Escape and Ctrl+C take the held Enter back, and that is all they do then (#2093). */
const isCancel = (input: Input) => input.type === 'text' && (input.text === '\x1b' || input.text === '\x03');

/**
 * The held Enter taken back, with every later one, so that nothing is submitted by it: what is left
 * of what waited is typed.
 */
export const letGo = (held: Held): Input[] => held?.queue.filter(input => !isEnter(input)) ?? [];

/** `input` typed while the files `uploading` are on their way: what goes now, and what is held. */
export function typedInto(held: Held, input: Input, uploading: string[]): {held: Held; send: Input[]} {
  if (!held) return isEnter(input) && uploading.length ? {held: {waits: uploading, queue: [input]}, send: []} : {held, send: [input]};
  // Not to the program too: there an Escape stops the running turn, and Ctrl+C clears the line.
  if (isCancel(input)) return {held: null, send: letGo(held)};
  return {held: {...held, queue: [...held.queue, input]}, send: []};
}

/**
 * The file `key` is typed. With the last one waited for, the held Enter goes, and what waited behind
 * it is typed by the same rule: a later Enter waits again for what uploads by then.
 */
export function arrived(held: Held, key: string, uploading: string[]): {held: Held; send: Input[]} {
  if (!held) return {held, send: []};
  const waits = held.waits.filter(one => one !== key);
  if (waits.length) return {held: {...held, waits}, send: []};
  const [enter, ...rest] = held.queue;
  return rest.reduce<{held: Held; send: Input[]}>(
    (now, input) => {
      const next = typedInto(now.held, input, uploading);
      return {held: next.held, send: [...now.send, ...next.send]};
    },
    {held: null, send: [enter]},
  );
}
