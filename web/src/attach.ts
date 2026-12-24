// The files of one field (#1713), with no page in it: each file's states, the `[name]` a field's
// text holds where a file was put, and the reference a send puts in its place.

export type Phase = 'uploading' | 'done' | 'failed';
export type Attached = {
  /** The page's own id of it. */
  key: string;
  /** What stands in the text, without the brackets; no two of a field are alike. */
  label: string;
  size: number;
  isPicture: boolean;
  phase: Phase;
  /** 0 to 1, while uploading. */
  part: number;
  /** The hub's name of it and the reference a text carries, once done. */
  file?: string;
  marker?: string;
  error?: string;
};

export type Move = {do: 'part'; part: number} | {do: 'done'; file: string; marker: string} | {do: 'fail'; error: string} | {do: 'retry'};

/** The whole lifecycle; a move not listed here is refused. Removing is allowed in every state. */
export const FROM: Record<Move['do'], Phase[]> = {part: ['uploading'], done: ['uploading'], fail: ['uploading'], retry: ['failed']};

export function moved(at: Attached, move: Move): Attached {
  if (!FROM[move.do].includes(at.phase)) return at;
  if (move.do === 'part') return {...at, part: move.part};
  if (move.do === 'done') return {...at, phase: 'done', part: 1, file: move.file, marker: move.marker};
  if (move.do === 'fail') return {...at, phase: 'failed', error: move.error};
  return {...at, phase: 'uploading', part: 0, error: undefined};
}

export const MAX_BYTES = 10 << 20;
export const MAX_FILES = 8;

export const token = (file: {label: string}) => `[${file.label}]`;

/** `name` as a label no other of `taken` has: one line, no brackets, short. */
export function labelFor(name: string, taken: Attached[]): string {
  const base = name.replace(/[\u0000-\u001f\u007f[\]"]+/g, '_').slice(0, 60) || 'file';
  const used = new Set(taken.map(file => file.label));
  let label = base;
  for (let n = 2; used.has(label); n++) label = `${base} ${n}`;
  return label;
}

/** `text` with `words` over the selection, set off from what is around, and where the caret goes. */
export function inserted(text: string, start: number, end: number, words: string): {text: string; caret: number} {
  const before = text.slice(0, start);
  const after = text.slice(end);
  const put = `${before && !/\s$/.test(before) ? ' ' : ''}${words}${/^\s/.test(after) ? '' : ' '}`;
  return {text: before + put + after, caret: before.length + put.length};
}

/** The files the text still holds: deleting a file's `[name]` takes it out of the send. */
export const heldIn = (text: string, files: Attached[] = []) => files.filter(file => text.includes(token(file)));

/** The text as it is sent: each file's reference where its `[name]` stands. */
export const composed = (text: string, files: Attached[] = []) =>
  heldIn(text, files).reduce((out, file) => (file.marker ? out.replace(token(file), () => file.marker!) : out), text);

/** Why the text cannot be sent yet, if it cannot. */
export function waits(text: string, files: Attached[] = []): string | null {
  const held = heldIn(text, files);
  const failed = held.find(file => file.phase === 'failed');
  if (failed) return `${failed.label} was not uploaded: ${failed.error}. Remove it or try again.`;
  const going = held.filter(file => file.phase === 'uploading').length;
  if (going) return going === 1 ? 'Waiting for a file to upload.' : `Waiting for ${going} files to upload.`;
  return held.length > MAX_FILES ? `A message takes at most ${MAX_FILES} files.` : null;
}

const REFERENCE = /\[file "([^"[\]]*)" af:[0-9A-Z]{26}\.(?:png|jpg|gif|webp|txt)(?: at [^\]\n]*)?\]/g;

/** A sent text as the board shows it: a file by its name. */
export const plain = (text: string) => text.replace(REFERENCE, '[$1]');

export const sizeSaid = (bytes: number) =>
  bytes < 1024 ? `${bytes} B` : bytes < 1 << 20 ? `${Math.round(bytes / 1024)} KB` : `${(bytes / (1 << 20)).toFixed(1)} MB`;
