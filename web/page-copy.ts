// The built page, copied to `.page/`, where the binary's build takes it from (#2006).
// `board-next.html` goes first out and last in: its time says how new the copy is. Read and
// written, not copied: a copy may keep the old time.
import {mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync} from 'node:fs';

const files = [
  'board-csp.txt',
  ...readdirSync('../src/board-app').map(name => `board-app/${name}`),
  'board-font-figtree.woff2',
  'board-font-mono.woff2',
  'board-font-mono-cyrillic.woff2',
  'board-next.html',
];
rmSync('.page/board-next.html', {force: true});
rmSync('.page/board-app', {recursive: true, force: true});
mkdirSync('.page/board-app', {recursive: true});
for (const file of files) writeFileSync(`.page/${file}`, readFileSync(`../src/${file}`));
