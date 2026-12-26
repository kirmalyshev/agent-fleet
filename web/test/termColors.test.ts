import assert from 'node:assert/strict';
import {test} from 'node:test';
import {LIGHT_BG, LIGHT_FG, LightColours, contrast, type Rgb} from '../src/termColors.ts';
import {DARK_ANSI, DARK_BG} from '../src/theme/terminal.ts';

/** The colours of the last cell `sgr` would draw. */
function drawn(sgr: string): {fg: Rgb; bg: Rgb} {
  const out = new LightColours().write(sgr);
  const at = (lead: string, else_: Rgb) => {
    const found = [...out.matchAll(new RegExp(`${lead};2;(\\d+);(\\d+);(\\d+)`, 'g'))].at(-1);
    return found ? ([+found[1], +found[2], +found[3]] as Rgb) : else_;
  };
  return {fg: at('38', LIGHT_FG), bg: at('48', LIGHT_BG)};
}

const reads = (sgr: string) => {
  const {fg, bg} = drawn(sgr);
  assert.ok(contrast(fg, bg) >= 4.5, `${JSON.stringify(sgr)}: ${fg} on ${bg} is ${contrast(fg, bg).toFixed(2)}`);
};

const FG = [...Array.from({length: 8}, (_, i) => `${30 + i}`), ...Array.from({length: 8}, (_, i) => `${90 + i}`), ...Array.from({length: 256}, (_, i) => `38;5;${i}`)];
const BG = [...Array.from({length: 8}, (_, i) => `${40 + i}`), ...Array.from({length: 8}, (_, i) => `${100 + i}`), ...Array.from({length: 256}, (_, i) => `48;5;${i}`)];

test('every ANSI and 256 colour reads as text, plain, bold, dim and inverse', () => {
  for (const fg of FG) for (const more of ['', ';1', ';2', ';7', ';2;7']) reads(`\x1b[${fg}${more}m`);
});

test('text reads on every coloured background, and true colour does too', () => {
  for (const bg of BG) for (const fg of ['39', '30', '37', '97', '2;39', '7']) reads(`\x1b[${fg};${bg}m`);
  const steps = [0, 34, 92, 128, 170, 215, 255];
  for (const r of steps) for (const g of steps) for (const b of steps) {
    reads(`\x1b[38;2;${r};${g};${b}m`);
    reads(`\x1b[38;2;230;230;230;48;2;${r};${g};${b}m`);
    reads(`\x1b[38:2::${r}:${g}:${b};2m`);
  }
});

test('a dark background becomes a light tint of its hue', () => {
  const {bg} = drawn('\x1b[48;2;34;92;43m');
  assert.ok(contrast(bg, LIGHT_BG) < 1.6, `${bg}`);
  assert.ok(bg[1] > bg[0] && bg[1] > bg[2], `${bg} is still green`);
});

test('the pen holds over parts, a cut sequence, a reset and a saved cursor', () => {
  const colours = new LightColours();
  assert.equal(colours.write('a\x1b[3'), 'a');
  const red = colours.write('1m');
  assert.match(red, /^\x1b\[0;38;2;179;23;63m$/);
  assert.equal(colours.write('\x1b[0m'), '\x1b[0m');
  assert.match(colours.write('\x1b[31m\x1b7\x1b[0m\x1b8\x1b[1m'), /\x1b\[0;1;38;2;179;23;63m$/);
  assert.equal(colours.write('\x1bc\x1b[1m'), '\x1bc\x1b[0;1m');
  const bytes = new TextEncoder().encode('…');
  assert.equal(colours.write(bytes.slice(0, 1)) + colours.write(bytes.slice(1)), '…');
});

test('the dark red, blue and magenta read on the dark ground, and white reads on them', () => {
  const rgb = (hex: string) => [1, 3, 5].map(at => parseInt(hex.replace(/^#(.)(.)(.)$/, '#$1$1$2$2$3$3').slice(at, at + 2), 16)) as Rgb;
  for (const [name, colour] of Object.entries(DARK_ANSI)) {
    assert.ok(contrast(rgb(colour), rgb(DARK_BG)) >= 4.5, name);
    // The default foreground and bright white.
    for (const white of ['#ffffff', '#eeeeec']) assert.ok(contrast(rgb(white), rgb(colour)) >= 3, `${white} on ${name}`);
  }
});
