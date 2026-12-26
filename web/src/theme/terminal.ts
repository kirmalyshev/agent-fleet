// The terminal's colours. xterm and the light theme's contrast sums want them written out, a CSS
// variable is not read by either, and the library has no terminal palette. The two grounds are the
// theme's: its card in the light one, its page in the dark one, where the 16 read best.
export const DARK_BG = '#110f18';
/** xterm's red, blue and magenta, hues kept, light enough to read on the dark ground: agents write
 * errors and links in them. */
export const DARK_ANSI = {red: '#ff0000', blue: '#4c82c6', magenta: '#9b70a2'};
export const LIGHT_BG_HEX = '#fdfcff';
export const LIGHT_FG_HEX = '#1c1a24';
export const SELECTION = '#cfc9e2';
/** The 16 ANSI colours as text on a light screen, in their order. */
export const ANSI = [
  '#1c1a24', '#b3173f', '#1a6b30', '#7a5200', '#1f4fc4', '#86289f', '#08636b', '#5d566d',
  '#69647a', '#bd2a17', '#1c7535', '#855a00', '#2f5bd6', '#9c35b8', '#0a6f79', '#35313f',
];
