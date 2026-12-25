import react from '@vitejs/plugin-react';
import {createHash} from 'node:crypto';
import {readFileSync} from 'node:fs';
import {transform} from 'lightningcss';
import {build, defineConfig, type Plugin, type UserConfig} from 'vite';

const LICENSES = 'board-next.licenses.md';
/** The licence report covers the bundled modules; these reach the page through CSS alone. */
const FROM_CSS = ['@fontsource-variable/figtree', '@fontsource-variable/jetbrains-mono'];

/**
 * The terminal's code, a second file the binary embeds: the page loads it when a pane is first shown
 * (#1767). Its first line names its bytes; the page is built knowing that line.
 */
async function terminal() {
  const built = await build({
    configFile: false,
    logLevel: 'warn',
    build: {write: false, assetsInlineLimit: () => true, license: {fileName: LICENSES}, lib: {entry: 'src/term.ts', formats: ['iife'], name: 'agentFleetTerm', fileName: 'term'}},
  });
  const files = [built].flat().flatMap(one => ('output' in one ? one.output : []));
  const [code, ...more] = files.filter(file => file.type === 'chunk');
  const licenses = files.find(file => file.type === 'asset' && file.fileName === LICENSES);
  if (!code || more.length || licenses?.type !== 'asset') throw new Error('the terminal code is not one script and its licences');
  const mark = `/* agent-fleet terminal ${createHash('sha256').update(code.code).digest('hex').slice(0, 16)} */`;
  const text = String(licenses.source);
  return {mark, text: `${mark}\n${code.code.trimEnd()}\n`, licenses: text.slice(text.indexOf('\n## '))};
}

/**
 * The page and its late part (#2090, #2166) are one build in two chunks: what only `src/late.ts` reaches
 * is late, and takes the rest from the page, so React, Astryx and every store exist once.
 */
function split() {
  const first = new Set<string>();
  const plan: Plugin = {
    name: 'split',
    buildEnd() {
      const todo = [...this.getModuleIds()].filter(id => id.endsWith('/index.html'));
      todo.forEach(id => first.add(id));
      // The bundler's own helpers, which both halves use.
      first.add('\0rolldown/runtime.js');
      while (todo.length) {
        const info = this.getModuleInfo(todo.pop()!)!;
        // Not the late part, which only the dev server imports as a module.
        for (const id of [...info.importedIds, ...info.dynamicallyImportedIds]) if (!first.has(id) && !id.endsWith('/src/late.ts')) (first.add(id), todo.push(id));
      }
    },
  };
  const groups = [
    {name: 'page', test: (id: string) => first.has(id), priority: 2},
    {name: 'late', test: (id: string) => !first.has(id), priority: 1},
  ];
  return {plan, first, output: {format: 'cjs' as const, codeSplitting: {includeDependenciesRecursively: false, groups}}};
}

/** The chunks as CommonJS modules of one small registry, which the late part adds to. */
// In parentheses: V8 then compiles the module as it reads it. Without them it skims the whole module
// and parses it again at the call, which cost a phone 180 ms on every visit.
const define = (file: string, code: string) => `__defined[${JSON.stringify(`./${file.split('/').pop()}`)}]=(function(require,module,exports){\n${code}\n});\n`;
const REGISTRY = 'const __defined={},__ran={};function __require(name){let m=__ran[name];if(!m){m=__ran[name]={exports:{}};__defined[name](__require,m,m.exports)}return m.exports}\nglobalThis.agentFleetModules={__defined,__require};\n';
/** Stands for the late file's first line until its bytes are known. */
const LATE_MARK = '__agent_fleet_late_mark__';

/**
 * Astryx ships the styles of every component in one sheet. A generated (StyleX) class that the
 * script never names can be on no element, so its rules go (#2090).
 */
function used(css: string, script: string) {
  const named = new Set(script.match(/[\w-]+/g));
  const unused = [...new Set(Array.from(css.matchAll(/\.(x[0-9a-z]{4,})(?![\w-])/g), ([, name]) => name))].filter(name => !named.has(name));
  return transform({filename: 'page.css', code: Buffer.from(css), minify: true, unusedSymbols: unused}).code.toString();
}

/** The page is one file the binary embeds, so its script and styles go into the HTML itself. */
function oneFile(name: string, term: Awaited<ReturnType<typeof terminal>>, first: Set<string>): Plugin {
  return {
    name: 'one-file',
    enforce: 'post',
    generateBundle: {
      // After Vite's licence report, which reads the scripts this step takes out.
      order: 'post',
      handler(_, bundle) {
        const page = bundle['index.html'];
        if (page?.type !== 'asset') throw new Error('no index.html in the build');
        let html = String(page.source);
        const inline = (tag: RegExp, text: string) => {
          if (!tag.test(html)) throw new Error(`the page has no ${tag}`);
          html = html.replace(tag, () => text);
        };
        const chunks = Object.values(bundle).filter(out => out.type === 'chunk');
        // Late: a chunk with none of the first screen's modules, the late entry among them.
        const isLate = (chunk: (typeof chunks)[number]) => chunk.name === 'late';
        const late = chunks.filter(isLate);
        const early = chunks.filter(chunk => !isLate(chunk));
        const entry = early.find(chunk => chunk.facadeModuleId?.endsWith('index.html'));
        const lateEntry = late.find(chunk => chunk.facadeModuleId?.endsWith('/src/late.ts'));
        if (!entry || !lateEntry) throw new Error('the page and its late part are not both there');
        const wrong = [...early.flatMap(c => c.moduleIds.filter(id => !first.has(id))), ...late.flatMap(c => c.moduleIds.filter(id => first.has(id)))];
        if (wrong.length) throw new Error(`in the wrong half: ${wrong.slice(0, 5).join(', ')}`);
        // The page runs before the late file is there, so nothing of it may wait for that file.
        const needs = early.flatMap(c => c.imports.filter(file => late.some(l => l.fileName === file)));
        if (needs.length) throw new Error(`the page needs the late part's ${needs.join(', ')}`);
        const request = (file: string) => `__require(${JSON.stringify(`./${file.split('/').pop()}`)})`;
        const lateCode = `'use strict';\n{const {__defined,__require}=globalThis.agentFleetModules;\n${late.map(c => define(c.fileName, c.code)).join('')}globalThis.agentFleetLate=${request(lateEntry.fileName)};}\n`;
        const pageCode = `${REGISTRY}${early.map(c => define(c.fileName, c.code)).join('')}${request(entry.fileName)};`;
        // Of both halves: the late part names the page's exports, so another page is another build.
        const mark = `/* agent-fleet late ${createHash('sha256').update(pageCode).update(lateCode).digest('hex').slice(0, 16)} */`;
        if (!pageCode.includes(LATE_MARK)) throw new Error('the page does not ask for its late part');
        const code = pageCode.replaceAll(LATE_MARK, mark).replaceAll('</script', '<\\/script').replaceAll('<!--', '\\x3C!--');
        inline(/<script type="module"[^>]*src="[^"]*"[^>]*><\/script>/, `<script type="module">${code}</script>`);
        const script = code + lateCode;
        for (const [file, out] of Object.entries(bundle)) {
          if (out === page) continue;
          if (file === LICENSES) {
            if (out.type !== 'asset') throw new Error(`${file} is not text`);
            const fonts = FROM_CSS.map(name => `## ${name}\n\n${readFileSync(`node_modules/${name}/LICENSE`, 'utf8').trim()}\n`);
            out.source = [String(out.source).trimEnd(), term.licenses.trim(), ...fonts].join('\n\n');
            continue;
          }
          if (out.type === 'asset') {
            if (!file.endsWith('.css')) throw new Error(`${file} would be another file`);
            inline(/<link rel="stylesheet"[^>]*>/, `<style>${used(String(out.source), script)}</style>`);
          }
          delete bundle[file];
        }
        this.emitFile({type: 'asset', fileName: 'board-late.js', source: `${mark}\n${lateCode}`});
        if (!bundle[LICENSES]) throw new Error('no licence report');
        delete bundle['index.html'];
        this.emitFile({type: 'asset', fileName: name, source: html.trimEnd() + '\n'});
        this.emitFile({type: 'asset', fileName: 'board-term.js', source: term.text});
      },
    },
  };
}

// Of a list, the first: the proxy takes one address.
const hub = (process.env.AGENT_FLEET_HUB ?? 'http://127.0.0.1:7710').split(',')[0].trim();

export default defineConfig(async (): Promise<UserConfig> => {
  const term = await terminal();
  const halves = split();
  return {
    plugins: [react(), halves.plan, oneFile('board-next.html', term, halves.first)],
    define: {__TERM_MARK__: JSON.stringify(term.mark), __LATE_MARK__: JSON.stringify(LATE_MARK)},
    publicDir: false,
    build: {outDir: '../src', emptyOutDir: false, assetsInlineLimit: () => true, chunkSizeWarningLimit: 4096, modulePreload: false, rolldownOptions: {input: {index: 'index.html', late: 'src/late.ts'}, preserveEntrySignatures: 'allow-extension', output: halves.output}, license: {fileName: LICENSES}},
    server: {proxy: Object.fromEntries(['/board', '/stats', '/flow', '/asks'].map(path => [path, {target: hub, ws: true}]))},
  };
});
