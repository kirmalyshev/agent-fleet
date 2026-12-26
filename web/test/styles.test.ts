// The built page carries no rule that only a class its script never names could match (#2090).
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {test} from 'node:test';

const page = readFileSync(new URL('../../src/board-next.html', import.meta.url), 'utf8');
/** The script that comes later names classes too (#2090). */
const late = ['main', 'tabs', 'term', 'lazy'].map(name => readFileSync(new URL(`../../src/board-app/${name}.js`, import.meta.url), 'utf8')).join('\n');

/** A selector list at its own commas, not those inside `:is()` and `:where()`. */
function selectors(list: string) {
  let depth = 0;
  let from = 0;
  const out: string[] = [];
  for (let i = 0; i <= list.length; i++) {
    if (list[i] === '(') depth++;
    else if (list[i] === ')') depth--;
    else if (i === list.length || (list[i] === ',' && !depth)) {
      out.push(list.slice(from, i));
      from = i + 1;
    }
  }
  return out;
}

test('no style rule is left for generated classes the script never names', () => {
  const part = (tag: RegExp) => Array.from(page.matchAll(tag), ([, text]) => text).join('\n');
  const named = new Set(late.match(/[\w-]+/g));
  // What is inside `:has()` or `:where()` is left as it is.
  const outer = (selector: string): string => (/\([^()]*\)/.test(selector) ? outer(selector.replace(/\([^()]*\)/g, '')) : selector);
  const dead = (selector: string) => Array.from(outer(selector).matchAll(/\.(x[0-9a-z]{4,})(?![\w-])/g)).some(([, name]) => !named.has(name));
  // The innermost blocks: what is before each brace is its selector list.
  const rules = Array.from(part(/<style>([\s\S]*?)<\/style>/g).matchAll(/([^{}]+)\{[^{}]*\}/g), ([, list]) => list);
  assert.ok(rules.length > 1000, `only ${rules.length} rules`);
  assert.deepEqual(rules.filter(list => selectors(list).every(dead)), []);
});
