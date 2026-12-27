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
 * Astryx ships the styles of every component in one sheet. A generated (StyleX) class that the
 * script never names can be on no element, so its rules go (#2090).
 */
function used(css: string, script: string) {
  const named = new Set(script.match(/[\w-]+/g));
  const unused = [...new Set(Array.from(css.matchAll(/\.(x[0-9a-z]{4,})(?![\w-])/g), ([, name]) => name))].filter(name => !named.has(name));
  return transform({filename: 'page.css', code: Buffer.from(css), minify: true, unusedSymbols: unused}).code.toString();
}

/** The scripts the build may give. The hub embeds each by name (src/hub.rs), so another name fails here. */
const CHUNKS = ['main.js', 'tabs.js', 'term.js', 'rolldown-runtime.js'];
/** What a file fetched later may name in an `import` of its own: what the page already has. */
const ALREADY_THERE = ['board-app/main.js', 'board-app/rolldown-runtime.js'];

/**
 * The page is HTML with its styles and its one inline script; its modules are files beside it, under
 * plain names in the repository. The hub serves them under the build's hash, which it writes into the
 * page, so no hash is committed (#2090).
 */
function page(name: string): Plugin {
  return {
    name: 'page',
    enforce: 'post',
    generateBundle: {
      // After Vite's licence report, which reads what this step renames.
      order: 'post',
      handler(_, bundle) {
        const index = bundle['index.html'];
        if (index?.type !== 'asset') throw new Error('no index.html in the build');
        let html = String(index.source);
        const replace = (tag: RegExp, text: string) => {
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
        replace(/<meta name="viewport"[^>]*>/, [...preloads, '<meta name="viewport" content="width=device-width, initial-scale=1" />'].join('\n    '));
        const chunks = Object.values(bundle).filter(out => out.type === 'chunk');
        const names = chunks.map(chunk => chunk.fileName.replace('board-app/', '')).sort();
        if (names.join() !== [...CHUNKS].sort().join()) throw new Error(`the build gives ${names.join(', ')}; the hub embeds ${CHUNKS.join(', ')}`);
        // One fetched file that needs another fails with it, and WebKit does not ask again: the retry
        // would never end.
        for (const chunk of chunks) {
          const needs = chunk.imports.filter(file => !ALREADY_THERE.includes(file));
          if (needs.length) throw new Error(`${chunk.fileName} imports ${needs.join(', ')}`);
        }
        // The bundler's helper is imported by `main.js`: named here, it is not asked for a round trip later.
        replace(/<script type="module"[^>]*src="[^"]*"[^>]*><\/script>/, '<link rel="modulepreload" href="/board/app/__BOARD_APP__/rolldown-runtime.js">\n    <script type="module" src="/board/app/__BOARD_APP__/main.js"></script>');
        const script = chunks.map(chunk => chunk.code).join('\n');
        for (const [file, out] of Object.entries(bundle)) {
          if (out === index || out.type === 'chunk') continue;
          if (file === LICENSES) {
            if (out.type !== 'asset') throw new Error(`${file} is not text`);
            const fonts = FROM_CSS.map(one => `## ${one}\n\n${readFileSync(`node_modules/${one}/LICENSE`, 'utf8').trim()}\n`);
            out.source = [String(out.source).trimEnd(), ...fonts].join('\n\n');
            continue;
          }
          if (!file.endsWith('.css')) throw new Error(`${file} would be another file`);
          let css = used(String(out.source), script);
          for (const [from, to] of paths) {
            if (!css.includes(from)) throw new Error(`no style names ${from}`);
            css = css.replaceAll(from, to);
          }
          replace(/<link rel="stylesheet"[^>]*>/, `<style>${css}</style>`);
          delete bundle[file];
        }
        // The policy names the page's own inline script by its hash, and nothing else inline.
        const inline = [...html.matchAll(/<script>([\s\S]*?)<\/script>/g)].map(([, code]) => `'sha256-${createHash('sha256').update(code).digest('base64')}'`);
        this.emitFile({type: 'asset', fileName: 'board-csp.txt', source: `default-src 'self'; font-src 'self'; img-src 'self' blob: data:; script-src 'self' ${inline.join(' ')}; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'`});
        delete bundle['index.html'];
        this.emitFile({type: 'asset', fileName: name, source: html.trimEnd() + '\n'});
      },
    },
  };
}

/**
 * The bundler splits at every `import()`, Astryx's own included: some fifty files. They are folded
 * into three. A first build says which of its files each module lands in and what each file imports:
 * what the entry imports is `main`, what `term.ts` adds is `term`, and
 * the rest is `tabs`: what `late.ts` adds, and what Astryx loads when first needed. A file for the
 * last alone would need modules of `tabs`, and be needed by none.
 */
async function grouping() {
  const built = await build({
    configFile: false,
    logLevel: 'silent',
    plugins: [react()],
    publicDir: false,
    build: {write: false, assetsInlineLimit: () => true, cssCodeSplit: false, modulePreload: false, chunkSizeWarningLimit: 4096},
  });
  const chunks = [built].flat().flatMap(one => ('output' in one ? one.output : [])).filter(out => out.type === 'chunk');
  const group = new Map<string, string>();
  const take = (name: string, is: (chunk: (typeof chunks)[number]) => boolean) => {
    const queue = chunks.filter(is);
    if (!queue.length) throw new Error(`no file is the start of ${name}`);
    const seen = new Set(queue);
    for (const chunk of queue) {
      for (const id of chunk.moduleIds) if (!group.has(id)) group.set(id, name);
      for (const file of chunk.imports) {
        const next = chunks.find(one => one.fileName === file)!;
        if (!seen.has(next)) (seen.add(next), queue.push(next));
      }
    }
  };
  take('main', chunk => chunk.isEntry);
  take('term', chunk => chunk.facadeModuleId?.endsWith('/src/term.ts') ?? false);
  return (id: string) => group.get(id) ?? (id.startsWith('\0') ? 'main' : 'tabs');
}

// Of a list, the first: the proxy takes one address.
const hub = (process.env.AGENT_FLEET_HUB ?? 'http://127.0.0.1:7710').split(',')[0].trim();

export default defineConfig(async (): Promise<UserConfig> => {
  const groupOf = await grouping();
  return {
  plugins: [react(), page('board-next.html')],
  publicDir: false,
  build: {
    outDir: '../src',
    emptyOutDir: false,
    assetsInlineLimit: file => !file.endsWith('.woff2'),
    cssCodeSplit: false,
    modulePreload: false,
    chunkSizeWarningLimit: 4096,
    license: {fileName: LICENSES},
    rolldownOptions: {output: {entryFileNames: 'board-app/main.js', chunkFileNames: 'board-app/[name].js', codeSplitting: {includeDependenciesRecursively: false, groups: [{name: groupOf}]}}},
  },
  server: {proxy: Object.fromEntries(['/board', '/stats', '/flow', '/asks'].map(path => [path, {target: hub, ws: true}]))},
  };
});
