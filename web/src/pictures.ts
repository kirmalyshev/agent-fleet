// An ask's pictures. An <img> cannot send the token, so each is fetched and shown as a blob.
import {useEffect, useState} from 'react';

const RETRY_MS = 10_000;
/** `ask/name` → blob URL. */
const blobs = new Map<string, string>();

export type Picture = {src?: string; isFailed: boolean};

export function usePicture(ask: string, name: string, token: string): Picture {
  const key = `${ask}/${name}`;
  const [picture, setPicture] = useState<Picture>(() => ({src: blobs.get(key), isFailed: false}));
  useEffect(() => {
    if (blobs.has(key)) return setPicture({src: blobs.get(key), isFailed: false});
    let isGone = false;
    let timer: number;
    const load = async () => {
      try {
        const path = `/asks/${encodeURIComponent(ask)}/images/${encodeURIComponent(name)}`;
        const reply = await fetch(path, {headers: {Authorization: `Bearer ${token}`}});
        if (!reply.ok) throw new Error(`${reply.status}`);
        const src = URL.createObjectURL(await reply.blob());
        blobs.set(key, src);
        if (!isGone) setPicture({src, isFailed: false});
      } catch {
        if (isGone) return;
        setPicture({isFailed: true});
        timer = window.setTimeout(load, RETRY_MS);
      }
    };
    void load();
    return () => {
      isGone = true;
      window.clearTimeout(timer);
    };
  }, [key, ask, name, token]);
  return picture;
}

/** Frees the blobs of pictures whose ask left the Inbox. */
export function keepPictures(images: Record<string, string[]>) {
  for (const [key, src] of blobs) {
    const [ask, name] = key.split('/');
    if (images[ask]?.includes(name)) continue;
    URL.revokeObjectURL(src);
    blobs.delete(key);
  }
}
