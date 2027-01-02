// The page declares no field of the board that the hub does not send (#2405): what goes out of the
// state, a task, an agent, … stands in `boardFields.txt` beside this, which the hub's own test holds.
import assert from 'node:assert/strict';
import {readFileSync, readdirSync} from 'node:fs';
import {test} from 'node:test';
import {fileURLToPath} from 'node:url';
import {parseSync} from 'vite';

type Node = {type: string; start: number; end: number; [key: string]: unknown};
/** A type as written, with the file whose names it uses. */
type Written = {node: Node; file: string};

const source = fileURLToPath(new URL('../src/', import.meta.url));
const list = readFileSync(new URL('boardFields.txt', import.meta.url), 'utf8');
const sent = new Map(list.split('\n').filter(l => l && !l.startsWith('#')).map(l => [l.slice(0, l.indexOf(':')), new Set(l.slice(l.indexOf(':') + 2).split(' '))]));

/** The maps of the state whose entries the list has. */
const MAPS: Record<string, string> = {tasks: 'task', agents: 'agent', hosts: 'host', blockers: 'blocker', asks: 'ask'};
/** Where the page says what the state is; Kanban's `Fleet` is the state itself. */
const STATES = [['board.ts', 'Board', 'state'], ['fleet.ts', 'Fleet', 'state'], ['rest.ts', 'Rest', 'state'], ['kanban.ts', 'Fleet']];

function walk(value: unknown, see: (node: Node) => void) {
  if (!value || typeof value !== 'object') return;
  if (Array.isArray(value)) return value.forEach(v => walk(v, see));
  if (typeof (value as Node).type === 'string') see(value as Node);
  Object.values(value).forEach(v => walk(v, see));
}

/** What `files` declares of the board: `file: entry.key`, every one, sorted. */
function declared(files: Map<string, string>, states: string[][]): string[] {
  const types = new Map<string, Written>();
  const imports = new Map<string, [string, string]>();
  const casts: {to: Written; map: string; isOne: boolean}[] = [];
  for (const [file, code] of files) {
    const {program, errors} = parseSync(file, code);
    assert.deepEqual(errors, [], file);
    walk(program, node => {
      if (node.type === 'TSTypeAliasDeclaration') types.set(`${file} ${(node.id as {name: string}).name}`, {node: node.typeAnnotation as Node, file});
      if (node.type === 'ImportDeclaration') {
        const from = new URL((node.source as {value: string}).value, `file:///${file}`).pathname.slice(1);
        for (const s of node.specifiers as {local: {name: string}; imported?: {name: string}}[]) if (s.imported) imports.set(`${file} ${s.local.name}`, [from, s.imported.name]);
      }
      if (node.type === 'TSAsExpression') {
        const of = node.expression as Node;
        const [, map, one] = code.slice(of.start, of.end).match(/\b(?:state|s)\??\.(\w+)(\[[^\]]*\]|\?\.\[[^\]]*\])?$/) ?? [];
        if (map && MAPS[map]) casts.push({to: {node: node.typeAnnotation as Node, file}, map, isOne: !!one});
      }
    });
  }
  /** The properties of a type, through names, `&`, `|` and `Board['state']`. */
  const keysOf = ({node, file}: Written): [string, Written][] => {
    switch (node.type) {
      case 'TSTypeLiteral':
        return (node.members as Node[]).filter(m => m.type === 'TSPropertySignature').map(m => {
          const key = m.key as {name?: string; value?: string};
          return [key.name ?? key.value!, {node: (m.typeAnnotation as {typeAnnotation: Node}).typeAnnotation, file}];
        });
      case 'TSIntersectionType': case 'TSUnionType':
        return (node.types as Node[]).flatMap(t => keysOf({node: t, file}));
      case 'TSParenthesizedType':
        return keysOf({node: node.typeAnnotation as Node, file});
      case 'TSIndexedAccessType': {
        const key = ((node.indexType as Node).literal as {value: string}).value;
        return keysOf({node: node.objectType as Node, file}).filter(([k]) => k === key).flatMap(([, t]) => keysOf(t));
      }
      case 'TSTypeReference': {
        const to = named(node, file);
        return to ? keysOf(to) : [];
      }
      default: return [];
    }
  };
  const named = (node: Node, file: string): Written | undefined => {
    const {name} = node.typeName as {name: string};
    const [from, as] = imports.get(`${file} ${name}`) ?? [file, name];
    return types.get(`${from} ${as}`);
  };
  /** The entries of a `Record<string, …>`, through names, `&` and `|`. */
  const entriesOf = ({node, file}: Written): Written[] => {
    if (node.type === 'TSIntersectionType' || node.type === 'TSUnionType') return (node.types as Node[]).flatMap(t => entriesOf({node: t, file}));
    if (node.type !== 'TSTypeReference') return [];
    if ((node.typeName as {name: string}).name === 'Record') return [{node: (node.typeArguments as {params: Node[]}).params[1], file}];
    const to = named(node, file);
    return to ? entriesOf(to) : [];
  };
  const found = new Set<string>();
  const entry = (name: string, type: Written) => {
    for (const [key, of] of keysOf(type)) {
      found.add(`${of.file}: ${name}.${key}`);
      if (name === 'task' && key === 'phase') entry('phase', of);
    }
  };
  for (const [file, name, ...path] of states) {
    let state = [types.get(`${file} ${name}`)].filter(t => t !== undefined);
    assert.ok(state.length, `${file} has no type ${name}`);
    for (const key of path) state = state.flatMap(keysOf).filter(([k]) => k === key).map(([, t]) => t);
    for (const [key, of] of state.flatMap(keysOf)) {
      found.add(`${of.file}: state.${key}`);
      if (MAPS[key]) for (const e of entriesOf(of)) entry(MAPS[key], e);
    }
  }
  for (const {to, map, isOne} of casts) for (const e of isOne ? [to] : entriesOf(to)) entry(MAPS[map], e);
  const item = types.get('inbox.ts Ask');
  if (item) entry('ask', item);
  return [...found].sort();
}

const off = (all: string[]) => all.filter(d => {
  const [entry, key] = d.slice(d.indexOf(': ') + 2).split('.');
  return !sent.get(entry)!.has(key);
});

test('the page declares no field of a board entry that the hub leaves out', () => {
  const names = (readdirSync(source, {recursive: true}) as string[]).map(f => f.replaceAll('\\', '/')).filter(f => /\.tsx?$/.test(f));
  const all = declared(new Map(names.map(f => [f, readFileSync(source + f, 'utf8')])), STATES);
  for (const entry of sent.keys()) assert.ok(all.some(d => d.includes(`: ${entry}.`)), `no type of the page's found for ${entry}: does this test still look in the right place?`);
  assert.deepEqual(off(all), [], 'the hub does not send these on /board: add each to web/test/boardFields.txt and take it off the list in src/hub/board_fields.rs, or do not read it');
});

test('a field off the list is found in a type, a phase, a cast and a question', () => {
  const files = new Map([
    // In double quotes: shards.test.ts looks for a test's own imports by the single ones.
    ['board.ts', `import type {Hand} from "./hand.ts"; export type Task = {title: string; phase?: {kind: string; assignment?: string}}; export type Board = {state: {tasks: Record<string, Task & Hand>; signals?: object}};`],
    ['hand.ts', 'export type Hand = {handoffs: string[]};'],
    ['inbox.ts', 'export type Ask = {passes?: string[]};'],
    ['tabs/a.ts', 'const a = (board.state.agents[id] as {worked?: string} | undefined)?.worked; const h = s.hosts as Record<string, {succeeds?: boolean}>;'],
  ]);
  assert.deepEqual(off(declared(files, [['board.ts', 'Board', 'state']])), [
    'board.ts: phase.assignment', 'board.ts: state.signals', 'hand.ts: task.handoffs', 'inbox.ts: ask.passes', 'tabs/a.ts: agent.worked', 'tabs/a.ts: host.succeeds',
  ]);
});
