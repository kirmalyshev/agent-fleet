// One file's way to the hub (#1713), and what the page holds of it that no storage can: the file
// itself, for a retry, and its picture.
import {MAX_BYTES, labelFor, type Attached, type Move} from './attach.ts';
import {TOKEN, load} from './storage.ts';

const kept = new Map<string, {file: File; src?: string}>();

/** A new entry for `file`, beside `taken`. */
export function attached(file: File, taken: Attached[]): Attached {
  const key = Array.from(crypto.getRandomValues(new Uint8Array(8)), b => b.toString(16).padStart(2, '0')).join('');
  const isPicture = file.type.startsWith('image/') && file.type !== 'image/svg+xml';
  kept.set(key, {file, src: isPicture ? URL.createObjectURL(file) : undefined});
  return {key, label: labelFor(file.name, taken), size: file.size, isPicture, phase: 'uploading', part: 0};
}

export const pictureOf = (key: string) => kept.get(key)?.src;

export function forgetFile(key: string) {
  const src = kept.get(key)?.src;
  if (src) URL.revokeObjectURL(src);
  kept.delete(key);
}

let underWay = 0;
const watchers = new Set<() => void>();
const count = (by: number) => {
  underWay += by;
  watchers.forEach(tell => tell());
};
/** The uploads on the wire, which a reload of the page would cut. */
export const uploads = {
  count: () => underWay,
  subscribe: (watch: () => void) => {
    watchers.add(watch);
    return () => void watchers.delete(watch);
  },
};

/** Sends the file of `entry`; `move` hears its progress and how it ended. */
export function upload({key, label}: Attached, move: (move: Move) => void) {
  const file = kept.get(key)?.file;
  if (!file) return move({do: 'fail', error: 'the page no longer has it; attach it again'});
  if (file.size > MAX_BYTES) return move({do: 'fail', error: 'a file is at most 10 MB'});
  const request = new XMLHttpRequest();
  request.open('POST', `/files?name=${encodeURIComponent(label)}`);
  request.setRequestHeader('Authorization', `Bearer ${load(TOKEN)}`);
  request.upload.onprogress = event => event.lengthComputable && move({do: 'part', part: event.loaded / event.total});
  request.onerror = request.ontimeout = () => move({do: 'fail', error: 'the hub is unreachable'});
  request.onload = () => {
    let said: {error?: string; file?: string; marker?: string} = {};
    try {
      said = JSON.parse(request.responseText);
    } catch {
      // A refusal of the body's size is plain text.
    }
    if (request.status === 200 && said.file && said.marker) move({do: 'done', file: said.file, marker: said.marker});
    else move({do: 'fail', error: said.error ?? `the hub answered ${request.status}`});
  };
  request.timeout = 120_000;
  // After `load`, `error` and `timeout` alike.
  request.onloadend = () => count(-1);
  count(1);
  request.send(file);
}
