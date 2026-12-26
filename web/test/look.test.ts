// The board's look is the library's and the theme's (#2090). What still stands outside them, a raw
// control, a colour or a corner written in place, is counted per file in `look_counts.txt`. No
// count may grow, and one that shrank is written down, so it cannot grow back.
import assert from 'node:assert/strict';
import {readFileSync, readdirSync} from 'node:fs';
import {test} from 'node:test';
import {fileURLToPath} from 'node:url';
import {parseSync} from 'vite';

const KINDS = ['control', 'colour', 'corner'] as const;
type Kind = (typeof KINDS)[number];

const INSTEAD: Record<Kind, string> = {
  control: "use the library's component (@astryxdesign/core: Button, TextInput, Link, Kbd, Table, …); one that cannot do it says why in a line, and its count goes up here in the same change",
  colour: 'use a colour of the theme, var(--color-…); a new one is a token in src/theme/fleetTheme.ts',
  corner: "give no radius, so the theme's corner applies, or var(--radius-…)",
};

const CONTROLS = new Set(['a', 'button', 'input', 'select', 'textarea', 'kbd', 'dialog', 'details', 'summary', 'progress', 'table']);
const WRITTEN = /#(?:[0-9a-f]{8}|[0-9a-f]{6}|[0-9a-f]{3,4})\b|\b(?:rgba?|hsla?|hwb|oklab|oklch|lab|lch)\(/gi;
const NAMED = /\b(?:white|black|red|green|blue|gr[ae]y|yellow|orange|purple|pink)\b/gi;
/** A property that takes a colour, where a colour's name is one. */
const PAINTS = /colou?r|background|border|outline|shadow|fill|stroke|foreground|cursor|selection/i;

type Node = {type: string; [key: string]: unknown};

const textOf = (node: Node | undefined): string | undefined =>
  node?.type === 'Literal' && typeof node.value === 'string'
    ? node.value
    : node?.type === 'TemplateLiteral'
      ? (node.quasis as {value: {raw: string}}[]).map(q => q.value.raw).join('…')
      : undefined;

/** What `code` has of each kind. */
function counted(name: string, code: string): Record<Kind, number> {
  const {program, errors} = parseSync(name, code);
  assert.deepEqual(errors, [], name);
  const n = {control: 0, colour: 0, corner: 0};
  const walk = (value: unknown) => {
    if (!value || typeof value !== 'object') return;
    if (Array.isArray(value)) return value.forEach(walk);
    const node = value as Node;
    if (node.type === 'JSXOpeningElement' && CONTROLS.has((node.name as {name?: string}).name ?? '')) n.control++;
    if (node.type === 'JSXAttribute' && (node.name as {name?: string}).name === 'role' && textOf(node.value as Node) === 'button') n.control++;
    if (node.type === 'Property') {
      const key = node.key as {name?: string; value?: string};
      const name = key.name ?? key.value ?? '';
      const said = textOf(node.value as Node);
      if (name === 'role' && said === 'button') n.control++;
      if (/^border\w*Radius$/.test(name) && !said?.startsWith('var(--radius')) n.corner++;
      // Its written colours are counted below, with every other string.
      if (PAINTS.test(name) && said) n.colour += said.replace(/var\([^()]*\)/g, '').match(NAMED)?.length ?? 0;
    }
    const said = node.type === 'TemplateElement' ? (node.value as {raw: string}).raw : node.type === 'Literal' ? textOf(node) : undefined;
    if (said) {
      n.colour += said.match(WRITTEN)?.length ?? 0;
      n.corner += said.match(/border(?:-[a-z]+)*-radius\s*:(?!\s*var\(--radius)/g)?.length ?? 0;
    }
    Object.values(node).forEach(walk);
  };
  walk(program);
  return n;
}

const source = fileURLToPath(new URL('../src/', import.meta.url));
const list = fileURLToPath(new URL('look_counts.txt', import.meta.url));

test('no file has more raw controls, colours or corners of its own than it had', () => {
  const now: string[] = [];
  for (const file of (readdirSync(source, {recursive: true}) as string[]).map(f => f.replaceAll('\\', '/')).sort()) {
    // The theme is where colours and corners are written.
    if (!/\.tsx?$/.test(file) || file.startsWith('theme/')) continue;
    const n = counted(file, readFileSync(source + file, 'utf8'));
    for (const kind of KINDS) if (n[kind]) now.push(`${file} ${kind} ${n[kind]}`);
  }
  const known = readFileSync(list, 'utf8').split('\n').filter(l => l && !l.startsWith('#'));
  const had = new Map(known.map(l => [l.slice(0, l.lastIndexOf(' ')), Number(l.slice(l.lastIndexOf(' ') + 1))]));
  const grown = now.filter(l => Number(l.slice(l.lastIndexOf(' ') + 1)) > (had.get(l.slice(0, l.lastIndexOf(' '))) ?? 0));
  const instead = [...new Set(grown.map(l => l.split(' ')[1] as Kind))].map(kind => `For a ${kind}: ${INSTEAD[kind]}.`);
  assert.ok(!grown.length, `over the counts of test/look_counts.txt:\n${grown.join('\n')}\n${instead.join('\n')}`);
  assert.deepEqual(now, known, `under the counts of test/look_counts.txt. Below its comment, write:\n${now.join('\n')}`);
});

test('a control, a colour and a corner are counted in the code alone', () => {
  const of = (code: string) => counted('a.tsx', code);
  assert.deepEqual(of("const a = <button style={{color: '#fff', background: 'rgba(0,0,0,.5)', borderRadius: 6}} />;"), {control: 1, colour: 2, corner: 1});
  assert.deepEqual(of("const b = <div role=\"button\" style={{color: 'white'}} />; const c = `1px solid #123456; border-radius: 4px ${1}`;"), {control: 1, colour: 2, corner: 1});
  for (const none of [
    '// #2090 <button> borderRadius: 4',
    "const a = <Button href=\"#inbox\" style={{color: 'var(--color-text-red)', borderRadius: 'var(--radius-inner)'}} />;",
    "const s = 'a red button, borderRadius';",
    "const t = <Token color=\"red\" />;",
  ]) {
    assert.deepEqual(of(none), {control: 0, colour: 0, corner: 0}, none);
  }
});
