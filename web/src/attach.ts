// The files of one field (#1713), with no page in it: each file's states, and the reference a send
// puts after the text for each.

export type Phase = 'uploading' | 'done' | 'failed';
export type Attached = {
  /** The page's own id of it. */
  key: string;
  label: string;
  size: number;
  isPicture: boolean;
  phase: Phase;
  /** 0 to 1, as the upload reports it; nothing shows it. */
  part: number;
  /** The hub's name of it and the reference a text carries, once done. */
  file?: string;
  marker?: string;
  error?: string;
};

export type Move = {do: 'part'; part: number} | {do: 'done'; file: string; marker: string} | {do: 'fail'; error: string};

/** The whole lifecycle; a move not listed here is refused. Removing is allowed in every state. */
export const FROM: Record<Move['do'], Phase[]> = {part: ['uploading'], done: ['uploading'], fail: ['uploading']};

export function moved(at: Attached, move: Move): Attached {
  if (!FROM[move.do].includes(at.phase)) return at;
  if (move.do === 'part') return {...at, part: move.part};
  if (move.do === 'done') return {...at, phase: 'done', file: move.file, marker: move.marker};
  return {...at, phase: 'failed', error: move.error};
}

export const MAX_BYTES = 10 << 20;
export const MAX_FILES = 8;

/** A file's name as the board takes it: one line, no brackets, short. */
export const labelFor = (name: string, _taken: Attached[]) => name.replace(/[\u0000-\u001f\u007f[\]"]+/g, '_').slice(0, 60) || 'file';

export const isUploading = (files: Attached[] = []) => files.some(file => file.phase === 'uploading');

/** The text as it is sent: the words, then each file's reference on a line of its own. */
export const composed = (text: string, files: Attached[] = []) => [text.trim(), ...files.flatMap(file => file.marker ?? [])].filter(Boolean).join('\n');

const REFERENCE = /[ \n]?\[file "([^"[\]]*)" af:([0-9A-Z]{26}\.(png|jpg|gif|webp|txt))(?: at [^\]\n]*)?\]/g;

export type SentFile = {name: string; file: string; isPicture: boolean};

/** A sent text taken apart again: its words and its files. */
export function parsed(text: string): {words: string; files: SentFile[]} {
  const files = [...text.matchAll(REFERENCE)].map(([, name, file, kind]) => ({name, file, isPicture: kind !== 'txt'}));
  return {words: text.replace(REFERENCE, '').trim(), files};
}

/** A sent text in one line of the board: its words, or its files' names when it has none. */
export function plain(text: string) {
  const {words, files} = parsed(text);
  return words || files.map(file => file.name).join(', ');
}
