import react from '@vitejs/plugin-react';
import {createHash} from 'node:crypto';
import {readFileSync} from 'node:fs';
import {defineConfig, type Plugin} from 'vite';

const LICENSES = 'board-next.licenses.md';
/** The licence report covers the bundled modules; these reach the page through CSS alone. */
const FROM_CSS = ['@fontsource-variable/figtree', '@fontsource-variable/jetbrains-mono'];

/** The page is one file the binary embeds, so its script and styles go into the HTML itself. */
function oneFile(name: string): Plugin {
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
        for (const [file, out] of Object.entries(bundle)) {
          if (out === page) continue;
          if (file === LICENSES) {
            if (out.type !== 'asset') throw new Error(`${file} is not text`);
            const fonts = FROM_CSS.map(name => `## ${name}\n\n${readFileSync(`node_modules/${name}/LICENSE`, 'utf8').trim()}\n`);
            out.source = [String(out.source).trimEnd(), ...fonts].join('\n\n');
            continue;
          }
          if (out.type === 'chunk') {
            const code = out.code.replaceAll('</script', '<\\/script').replaceAll('<!--', '\\x3C!--');
            inline(/<script type="module"[^>]*src="[^"]*"[^>]*><\/script>/, `<script type="module">${code}</script>`);
          } else if (file.endsWith('.css')) {
            inline(/<link rel="stylesheet"[^>]*>/, `<style>${out.source}</style>`);
          } else {
            throw new Error(`${file} would be a second file`);
          }
          delete bundle[file];
        }
        if (!bundle[LICENSES]) throw new Error('no licence report');
        // The page's own name, from its content, for what it keeps between visits (#1534).
        if (!html.includes('__AF_PAGE_ID__')) throw new Error('the page has no place for its name');
        html = html.replaceAll('__AF_PAGE_ID__', createHash('sha256').update(html).digest('hex').slice(0, 16));
        delete bundle['index.html'];
        this.emitFile({type: 'asset', fileName: name, source: html.trimEnd() + '\n'});
      },
    },
  };
}

// Of a list, the first: the proxy takes one address.
const hub = (process.env.AGENT_FLEET_HUB ?? 'http://127.0.0.1:7710').split(',')[0].trim();

export default defineConfig({
  plugins: [react(), oneFile('board-next.html')],
  publicDir: false,
  build: {outDir: '../src', emptyOutDir: false, assetsInlineLimit: () => true, chunkSizeWarningLimit: 4096, rolldownOptions: {output: {codeSplitting: false}}, license: {fileName: LICENSES}},
  server: {proxy: Object.fromEntries(['/board', '/stats', '/flow', '/asks'].map(path => [path, {target: hub, ws: true}]))},
});
