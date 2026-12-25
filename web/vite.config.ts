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
 * Astryx ships the styles of every component in one sheet. A generated (StyleX) class that the
 * script never names can be on no element, so its rules go (#2090).
 */
function used(css: string, script: string) {
  const named = new Set(script.match(/[\w-]+/g));
  const unused = [...new Set(Array.from(css.matchAll(/\.(x[0-9a-z]{4,})(?![\w-])/g), ([, name]) => name))].filter(name => !named.has(name));
  return transform({filename: 'page.css', code: Buffer.from(css), minify: true, unusedSymbols: unused}).code.toString();
}

/** The page is one file the binary embeds, so its script and styles go into the HTML itself. */
function oneFile(name: string, term: Awaited<ReturnType<typeof terminal>>): Plugin {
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
        const script = Object.values(bundle).map(out => (out.type === 'chunk' ? out.code : '')).join('\n');
        for (const [file, out] of Object.entries(bundle)) {
          if (out === page) continue;
          if (file === LICENSES) {
            if (out.type !== 'asset') throw new Error(`${file} is not text`);
            const fonts = FROM_CSS.map(name => `## ${name}\n\n${readFileSync(`node_modules/${name}/LICENSE`, 'utf8').trim()}\n`);
            out.source = [String(out.source).trimEnd(), term.licenses.trim(), ...fonts].join('\n\n');
            continue;
          }
          if (out.type === 'chunk') {
            const code = out.code.replaceAll('</script', '<\\/script').replaceAll('<!--', '\\x3C!--');
            inline(/<script type="module"[^>]*src="[^"]*"[^>]*><\/script>/, `<script type="module">${code}</script>`);
          } else if (file.endsWith('.css')) {
            inline(/<link rel="stylesheet"[^>]*>/, `<style>${used(String(out.source), script)}</style>`);
          } else {
            throw new Error(`${file} would be a second file`);
          }
          delete bundle[file];
        }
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
  return {
    plugins: [react(), oneFile('board-next.html', term)],
    define: {__TERM_MARK__: JSON.stringify(term.mark)},
    publicDir: false,
    build: {outDir: '../src', emptyOutDir: false, assetsInlineLimit: () => true, chunkSizeWarningLimit: 4096, rolldownOptions: {output: {codeSplitting: false}}, license: {fileName: LICENSES}},
    server: {proxy: Object.fromEntries(['/board', '/stats', '/flow', '/asks'].map(path => [path, {target: hub, ws: true}]))},
  };
});
