// Makes every icon file from ship.svg. After a change to it, from the checkout, with web/'s packages
// and Playwright's Chromium installed: node assets/icon/render.mjs, then build web/ again.
import {readFileSync, writeFileSync} from 'node:fs';
import {createRequire} from 'node:module';

const root = new URL('../../', import.meta.url);
const {chromium} = createRequire(new URL('web/package.json', root))('playwright');

const master = readFileSync(new URL('assets/icon/ship.svg', root), 'utf8').replace(/\s*<!--[\s\S]*?-->/g, '');
const paths = [...master.matchAll(/<path [^>]*\/>/g)].map(([path]) => path);
const navy = /<rect [^>]*fill="(#\w+)"/.exec(master)[1];

/** Up to 48 px: the ship takes more of the tile, with a heavier stroke, so it still reads at 16. */
const small = master.replace('translate(248 248) scale(22)', 'translate(80 80) scale(36)').replace('stroke-width="2"', 'stroke-width="2.6"');
const design = size => (size <= 48 ? small : master);
/** A desktop has no mask of its own: the tile brings its round corners. */
const rounded = svg => svg.replace('<rect ', '<rect rx="224" ');
/** macOS's grid: the tile is 824 of 1024, the rest clear. */
const inMargin = svg => svg.replace(/(<svg [^>]*>)([\s\S]*)(<\/svg>)/, '$1<g transform="translate(100 100) scale(0.8046875)">$2</g>$3');

const browser = await chromium.launch();
const page = await browser.newPage();
// Through a canvas: its PNG is always RGBA, which Tauri asks for, also where every pixel is opaque.
async function png(svg, size) {
  const data = await page.evaluate(
    async ([svg, size]) => {
      const image = new Image();
      image.src = `data:image/svg+xml,${encodeURIComponent(svg.replace('<svg ', `<svg width="${size}" height="${size}" `))}`;
      await image.decode();
      const canvas = Object.assign(document.createElement('canvas'), {width: size, height: size});
      canvas.getContext('2d').drawImage(image, 0, 0);
      return canvas.toDataURL('image/png').split(',')[1];
    },
    [svg, size],
  );
  return Buffer.from(data, 'base64');
}
const write = (path, bytes) => writeFileSync(new URL(path, root), bytes);
const u32 = (n, isLittle) => {
  const bytes = Buffer.alloc(4);
  bytes[isLittle ? 'writeUInt32LE' : 'writeUInt32BE'](n);
  return bytes;
};

// The phones cut their own shape: a full square, every pixel opaque.
write('mobile/app/icons/icon.png', await png(master, 1024));

for (const [name, size] of [['32x32', 32], ['128x128', 128], ['128x128@2x', 256], ['icon', 512]]) {
  write(`desktop/icons/${name}.png`, await png(rounded(design(size)), size));
}

// The two small sizes to look at; at 1024 it is the phone app's icon.
for (const size of [64, 16]) write(`assets/icon/preview-${size}.png`, await png(rounded(design(size)), size));

// ICO: a directory of PNGs; 32 first, the one Tauri takes for the window.
const sizes = [32, 16, 24, 48, 64, 256];
const images = [];
for (const size of sizes) images.push(await png(rounded(design(size)), size));
let offset = 6 + 16 * sizes.length;
const directory = sizes.map((size, i) => {
  const entry = Buffer.from([size % 256, size % 256, 0, 0, 1, 0, 32, 0, ...u32(images[i].length, true), ...u32(offset, true)]);
  offset += images[i].length;
  return entry;
});
write('desktop/icons/icon.ico', Buffer.concat([Buffer.from([0, 0, 1, 0, sizes.length, 0]), ...directory, ...images]));

// ICNS: the name of each block says its size; all of them PNGs.
const blocks = [];
for (const [type, size] of [['icp4', 16], ['icp5', 32], ['ic11', 32], ['ic12', 64], ['ic07', 128], ['ic13', 256], ['ic08', 256], ['ic14', 512], ['ic09', 512], ['ic10', 1024]]) {
  const image = await png(inMargin(rounded(design(size))), size);
  blocks.push(Buffer.concat([Buffer.from(type), u32(image.length + 8), image]));
}
const body = Buffer.concat(blocks);
write('desktop/icons/icon.icns', Buffer.concat([Buffer.from('icns'), u32(body.length + 8), body]));
await browser.close();

// The tab's icon, in the page itself: a 16 x 16 box, where Frame.tsx draws its "waiting" dot.
const ship = paths.join('').replaceAll('"', "'");
const favicon =
  `<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 16 16'><rect width='16' height='16' rx='3.5' fill='${navy}'/>` +
  `<g transform='translate(0.2 0.5) scale(0.65)' fill='none' stroke='#fff' stroke-width='2.6' stroke-linecap='round' stroke-linejoin='round'>${ship}</g></svg>`;
const href = `data:image/svg+xml,${favicon.replace(/[<>#%]/g, encodeURIComponent)}`;
const index = new URL('web/index.html', root);
writeFileSync(index, readFileSync(index, 'utf8').replace(/(<link rel="icon" href=")[^"]*/, (_, tag) => tag + href));
