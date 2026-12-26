// The board's fonts as the hub serves them (#2293), for a test's hub.
import {readFileSync} from 'node:fs';

/** The bytes of the font a path asks for; `undefined` for any other path. */
export function fontAt(pathname: string) {
  const name = /^\/board\/font\/([a-z-]+)-[0-9a-f]{16}\.woff2$/.exec(pathname)?.[1];
  return name ? readFileSync(new URL(`../../src/board-font-${name}.woff2`, import.meta.url)) : undefined;
}
