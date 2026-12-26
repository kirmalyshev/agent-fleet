import react from '@vitejs/plugin-react';
import {createHash} from 'node:crypto';
import {readFileSync} from 'node:fs';
import {transform} from 'lightningcss';
import {build, defineConfig, type Plugin, type UserConfig} from 'vite';

const LICENSES = 'board-next.licenses.md';
/** The licence report covers the bundled modules; these reach the page through CSS alone. */
const FROM_CSS = ['@fontsource-variable/figtree', '@fontsource-variable/jetbrains-mono'];

/**
 * The fonts, each a file the binary embeds and the hub serves at a path with a hash of its bytes, kept
 * by the browser for good (#2293). By the package's name of the file: ours, and whether the page asks
 * for it before its text does.
 */
const FONTS: Record<string, {name: string; isEarly: boolean}> = {
  'figtree-latin-wght-normal.woff2': {name: 'figtree', isEarly: true},
  'jetbrains-mono-latin-wght-normal.woff2': {name: 'mono', isEarly: true},
  'jetbrains-mono-cyrillic-wght-normal.woff2': {name: 'mono-cyrillic', isEarly: false},
};

/** `fnv1a` of `src/hub.rs`, which names the same path from the same bytes. */
function fnv1a(bytes: Uint8Array) {
  let hash = 0xcbf29ce484222325n;
  for (const byte of bytes) hash = BigInt.asUintN(64, (hash ^ BigInt(byte)) * 0x100000001b3n);
  return hash.toString(16).padStart(16, '0');
}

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

const LATE = 'src/late.ts';
/** The page's own modules, as the late file has them: `page:3` is the third it asks for. */
const FROM_PAGE = '\0page:';
/** The module that puts on `agentFleetPage` what the late file takes from the page. */
const GIVEN = 'virtual:page-gives';
/** Library modules of functions and constants alone, with no state: the late file has its own copy of
 *  what it uses, so the page keeps no export for it. Any other module in both fails the build. */
const TWICE = [
  'utils/characters.js',
  'utils/color.js',
  'motion/opacityFloor.js',
  'theme/tokens.stylex.js',
  'Field/inputStyles.stylex.js',
  'DropdownMenu/menuTouchAction.stylex.js',
  'i18n/generated-english/',
].map(path => `/node_modules/@astryxdesign/core/dist/${path}`);
const isTwice = (id: string) => TWICE.some(path => id.includes(path));
/** Whole in the page anyway: these may be asked for as a whole. */
const WHOLE = /\/node_modules\/(react|react-dom)\//;

/** The modules of the page's script, as a build of the page alone has them. */
async function pageModules() {
  const built = await build({
    configFile: false,
    logLevel: 'warn',
    plugins: [react()],
    define: {__TERM_MARK__: '""', __LATE_MARK__: '""'},
    publicDir: false,
    build: {write: false, assetsInlineLimit: () => true, modulePreload: false, chunkSizeWarningLimit: 4096, rolldownOptions: {output: {codeSplitting: false}}},
  });
  const chunks = [built].flat().flatMap(one => ('output' in one ? one.output : [])).filter(out => out.type === 'chunk');
  // Not the bundler's own helpers, which each build has for itself.
  return new Set(chunks.flatMap(chunk => chunk.moduleIds).filter(id => !id.startsWith('\0')));
}

/** What a module reads of the namespace it imports as `name`; `*` when it does more than read members. */
function membersOf(tree: unknown, name: string): string[] {
  const read: string[] = [];
  const walk = (node: any) => {
    if (Array.isArray(node)) return node.forEach(walk);
    if (!node || typeof node.type !== 'string' || node.type === 'ImportDeclaration') return;
    if (node.type === 'MemberExpression' && !node.computed && node.object.type === 'Identifier' && node.object.name === name) return void read.push(node.property.name);
    if (node.type === 'Identifier' && node.name === name) return void read.push('*');
    // A key or a member's name is not the namespace, whatever it is called.
    const isNamed = (key: string) => !node.computed && ((node.type === 'MemberExpression' && key === 'property') || (node.type === 'Property' && key === 'key' && !node.shorthand) || (node.type === 'MethodDefinition' && key === 'key'));
    for (const [key, child] of Object.entries(node)) if (child && typeof child === 'object' && !isNamed(key)) walk(child);
  };
  walk(tree);
  return read;
}

/**
 * What the page does not carry (#2090, #2166), a build of its own as the terminal is: the modules only
 * `src/late.ts` reaches. A module of the page's script is not built into it: it reads that module's
 * names from `globalThis.agentFleetPage`, so React, Astryx and every store exist once.
 */
async function latePart() {
  const page = await pageModules();
  const asked: string[] = [];
  /** By importer and the words it imports: which of `asked` that is. */
  const imports = new Map<string, number>();
  /** By the same: the names imported by those words; `*` is all of it. */
  const written = new Map<string, string[]>();
  /** By `asked`: what the module reads, once the first build has found its names. The page gives an
   *  array, so that no name is in the page: the late file has them, with their places in it. */
  const reads = new Map<number, string>();
  const fromPage: Plugin = {
    name: 'from-page',
    enforce: 'pre',
    async resolveId(source, importer, options) {
      const found = await this.resolve(source, importer, {...options, skipSelf: true});
      if (!found || !page.has(found.id) || isTwice(found.id)) return null;
      if (!asked.includes(found.id)) asked.push(found.id);
      imports.set(`${importer}\n${source}`, asked.indexOf(found.id));
      return `${FROM_PAGE}${asked.indexOf(found.id)}`;
    },
    // CommonJS, so the bundler needs no list of its names. Not `external`: it named some of those
    // and bound none.
    load: id => (id.startsWith(FROM_PAGE) ? `module.exports = ${reads.get(Number(id.slice(FROM_PAGE.length))) ?? '{}'};` : null),
  };
  // The bundler does not say which names a module imports, so they are read off each module. A module
  // is read before its imports are resolved: the two are put together after the build.
  const names: Plugin = {
    name: 'page-names',
    enforce: 'post',
    transform(code, importer) {
      const tree = this.parse(code) as any;
      for (const node of tree.body) {
        if (!node.source) continue;
        const key = `${importer}\n${node.source.value}`;
        const word = (name: any) => name.name ?? name.value;
        const list = written.get(key) ?? written.set(key, []).get(key)!;
        if (node.type === 'ExportAllDeclaration') list.push('*');
        for (const one of node.specifiers ?? [])
          if (one.type === 'ImportNamespaceSpecifier') list.push(...membersOf(tree, one.local.name));
          else list.push(one.type === 'ImportDefaultSpecifier' ? 'default' : word(one.imported ?? one.local));
      }
      return null;
    },
  };
  const pass = () => build({
    configFile: false,
    logLevel: 'warn',
    plugins: [react(), fromPage, names],
    define: {'process.env.NODE_ENV': '"production"'},
    publicDir: false,
    build: {
      write: false,
      assetsInlineLimit: () => true,
      license: {fileName: LICENSES},
      lib: {entry: LATE, formats: ['iife'], name: 'agentFleetLate', fileName: 'late'},
    },
  });
  const output = async () => {
    const files = [await pass()].flat().flatMap(one => ('output' in one ? one.output : []));
    const [code, ...more] = files.filter(file => file.type === 'chunk');
    const licenses = files.find(file => file.type === 'asset' && file.fileName === LICENSES);
    if (!code || more.length || licenses?.type !== 'asset' || files.length !== 2) throw new Error('the late part is not one script and its licences');
    if (code.imports.length) throw new Error(`the late part imports ${code.imports.join(', ')}, which nothing gives it`);
    return {code, licenses};
  };
  // The first build finds which names of which modules; the second reads each at its place.
  // Places go by module id: `asked` is in the order modules happened to resolve, another each run.
  const found = (await output()).code.moduleIds.filter(id => id.startsWith(FROM_PAGE)).map(id => Number(id.slice(FROM_PAGE.length))).sort((a, b) => (asked[a] < asked[b] ? -1 : 1));
  const bound = new Map<number, Set<string>>();
  for (const [key, index] of imports) for (const name of written.get(key) ?? []) (bound.get(index) ?? bound.set(index, new Set()).get(index)!).add(name);
  const whole: string[] = [];
  let places = 0;
  const at = () => `globalThis.agentFleetPage[${places++}]`;
  const gives = found.map(index => {
    // None found: a CommonJS module asks for it, which takes all of it.
    const names = [...(bound.get(index) ?? [])].sort();
    // A default beside names, of React: all of it, which the page has anyway, serves as both.
    const isWhole = names.includes('*') || !names.length || (names.includes('default') && names.length > 1 && WHOLE.test(asked[index]));
    if (isWhole && !WHOLE.test(asked[index])) whole.push(asked[index]);
    // The bundler reads a default import of the page as all that the page gives for the module.
    if (!isWhole && names.length > 1 && names.includes('default')) throw new Error(`the late part asks ${asked[index]} for its default and more: import one or the other`);
    // All of a module, or a default alone, is given as itself.
    const isItself = isWhole || names.join() === 'default';
    reads.set(index, isItself ? at() : `{${names.map(name => `${JSON.stringify(name)}: ${at()}`).join(', ')}}`);
    return {index, id: asked[index], names: isWhole ? null : names};
  });
  if (whole.length) throw new Error(`the late part asks for all of these, which keeps all of each in the page; import names:\n${whole.join('\n')}`);
  const {code, licenses} = await output();
  return {code: code.code.trimEnd(), gives, modules: code.moduleIds.filter(id => !id.startsWith('\0')), licenses: String(licenses.source)};
}

/** The page's one line for the late part. A name the page's module does not export fails the build. */
function pageGives(late: Awaited<ReturnType<typeof latePart>>): Plugin {
  return {
    name: 'page-gives',
    apply: 'build',
    resolveId: source => (source === GIVEN ? `\0${GIVEN}` : null),
    load(id) {
      if (id !== `\0${GIVEN}`) return null;
      const imports: string[] = [];
      // In the order the late file counts them.
      const given = late.gives.flatMap(({index, id, names}) => {
        const from = JSON.stringify(id);
        if (!names) return (imports.push(`import * as m${index} from ${from};`), [`m${index}`]);
        if (names.join() === 'default') return (imports.push(`import m${index} from ${from};`), [`m${index}`]);
        imports.push(`import {${names.map((name, i) => `${name} as m${index}_${i}`).join(', ')}} from ${from};`);
        // Plain values: this module runs once all it imports has run.
        return names.map((_, i) => `m${index}_${i}`);
      });
      return `${imports.join('\n')}\nglobalThis.agentFleetPage = [${given.join(', ')}];\n`;
    },
    transform: (code, id) => (id.endsWith('/src/main.tsx') ? `${code}\nimport '${GIVEN}';\n` : null),
  };
}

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

/** The page is one file the binary embeds, so its script and styles go into the HTML itself; its fonts beside it. */
function oneFile(name: string, term: Awaited<ReturnType<typeof terminal>>, late: Awaited<ReturnType<typeof latePart>>): Plugin {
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
        // Where the styles name each font as the bundle has it: where the hub serves it.
        const paths = new Map<string, string>();
        const preloads: string[] = [];
        for (const [file, out] of Object.entries(bundle)) {
          if (!file.endsWith('.woff2') || out.type !== 'asset' || typeof out.source === 'string') continue;
          const font = FONTS[out.originalFileNames[0]?.split('/').pop() ?? ''];
          if (!font) throw new Error(`${out.originalFileNames} is a font with no name in FONTS`);
          const path = `/board/font/${font.name}-${fnv1a(out.source)}.woff2`;
          paths.set(`/${file}`, path);
          // `crossorigin`: a font is asked for so, and another kind of request is not taken for it.
          if (font.isEarly) preloads.push(`<link rel="preload" as="font" type="font/woff2" href="${path}" crossorigin>`);
          this.emitFile({type: 'asset', fileName: `board-font-${font.name}.woff2`, source: out.source});
          delete bundle[file];
        }
        if (paths.size !== Object.keys(FONTS).length) throw new Error(`the build has ${paths.size} of the fonts`);
        inline(/<meta name="viewport"[^>]*>/, [...preloads, '<meta name="viewport" content="width=device-width, initial-scale=1" />'].join('\n    '));
        const [entry, ...others] = Object.values(bundle).filter(out => out.type === 'chunk');
        if (!entry || others.length) throw new Error('the page is not one script');
        // Twice would be two Reacts, or two of a store.
        const both = late.modules.filter(id => entry.moduleIds.includes(id) && !isTwice(id));
        if (both.length) throw new Error(`in the page and in the late part: ${both.slice(0, 5).join(', ')}`);
        // Of both: the late part reads the page's names, so another page is another build.
        const mark = `/* agent-fleet late ${createHash('sha256').update(entry.code).update(late.code).digest('hex').slice(0, 16)} */`;
        if (!entry.code.includes(LATE_MARK)) throw new Error('the page does not ask for its late part');
        const code = entry.code.replaceAll(LATE_MARK, mark).replaceAll('</script', '<\\/script').replaceAll('<!--', '\\x3C!--');
        inline(/<script type="module"[^>]*src="[^"]*"[^>]*><\/script>/, `<script type="module">${code}</script>`);
        const script = code + late.code;
        for (const [file, out] of Object.entries(bundle)) {
          if (out === page) continue;
          if (file === LICENSES) {
            if (out.type !== 'asset') throw new Error(`${file} is not text`);
            const fonts = FROM_CSS.map(name => `## ${name}\n\n${readFileSync(`node_modules/${name}/LICENSE`, 'utf8').trim()}\n`);
            const own = String(out.source).trimEnd();
            // What only the late part has: a package the page's report names already is not named twice.
            const added = late.licenses.split(/\n(?=## )/).slice(1).filter(section => !own.includes(section.split('\n')[0]));
            out.source = [own, ...added.map(section => section.trim()), term.licenses.trim(), ...fonts].join('\n\n');
            continue;
          }
          if (out.type === 'asset') {
            if (!file.endsWith('.css')) throw new Error(`${file} would be another file`);
            let css = used(String(out.source), script);
            for (const [from, to] of paths) {
              if (!css.includes(from)) throw new Error(`no style names ${from}`);
              css = css.replaceAll(from, to);
            }
            inline(/<link rel="stylesheet"[^>]*>/, `<style>${css}</style>`);
          }
          delete bundle[file];
        }
        this.emitFile({type: 'asset', fileName: 'board-late.js', source: `${mark}\n${late.code}\n`});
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
  const late = await latePart();
  return {
    plugins: [react(), pageGives(late), oneFile('board-next.html', term, late)],
    define: {__TERM_MARK__: JSON.stringify(term.mark), __LATE_MARK__: JSON.stringify(LATE_MARK)},
    publicDir: false,
    build: {outDir: '../src', emptyOutDir: false, assetsInlineLimit: file => !file.endsWith('.woff2'), chunkSizeWarningLimit: 4096, rolldownOptions: {output: {codeSplitting: false}}, license: {fileName: LICENSES}},
    server: {proxy: Object.fromEntries(['/board', '/stats', '/flow', '/asks'].map(path => [path, {target: hub, ws: true}]))},
  };
});
