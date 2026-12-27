// The built page's files, served as the hub serves them: under the build's path.
import {readFileSync} from 'node:fs';

const built = (path: string) => readFileSync(new URL(`../../src/${path}`, import.meta.url), 'utf8');

export const boardPage = () => built('board-next.html').replaceAll('__BOARD_APP__', 'test');

/** The script a path asks for, or `undefined` when it names none. */
export const appFile = (path: string) => {
  const name = /^\/board\/app\/test\/([\w.-]+\.js)$/.exec(path)?.[1];
  return name ? built(`board-app/${name}`) : undefined;
};
