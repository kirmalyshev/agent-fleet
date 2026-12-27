// What a key in a pane's composer does (#1465). No DOM here.

type Press = {key: string; shiftKey: boolean; altKey: boolean; isComposing: boolean; keyCode: number};

/**
 * Whether a computer's page has the message field under a terminal: with the fleet's setting. A
 * touch screen has it either way, as typing into a terminal there is hard. By the main pointer:
 * `any-pointer` would take a laptop with a touch screen too.
 */
export const hasMessageField = (isSetOn: boolean) => isSetOn || matchMedia('(pointer: coarse)').matches;

/** Enter sends on a computer; on a phone it is a new line, and the button sends. */
export function sends({key, shiftKey, altKey, isComposing, keyCode}: Press, isPhone: boolean) {
  // 229: a key an input method has taken, as some browsers say the Enter that ends composing.
  return key === 'Enter' && !shiftKey && !altKey && !isComposing && keyCode !== 229 && !isPhone;
}

/** How many sent messages one agent keeps. */
export const KEPT = 20;

/** `sent` with `text` as its newest. */
export const remembered = (sent: string[] = [], text: string) => [...sent.filter(one => one !== text), text].slice(-KEPT);

/**
 * ↑ and ↓ over what was sent from here, oldest first. ↑ starts from an empty field, and goes on
 * while the field still holds what it brought back; past the newest the field is empty again.
 * `null`: the key is the field's own.
 */
export function recalled(sent: string[], draft: string, at: number | null, step: -1 | 1): {draft: string; at: number | null} | null {
  if (at === null || sent[at] !== draft) return step === -1 && !draft && sent.length ? {draft: sent[sent.length - 1], at: sent.length - 1} : null;
  const next = at + step;
  if (next >= sent.length) return {draft: '', at: null};
  return next < 0 ? null : {draft: sent[next], at: next};
}
