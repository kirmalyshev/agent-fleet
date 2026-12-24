// The terminal in the light theme (#1465). Programs pick their colours for a dark screen, so what
// they send is rewritten for a light one before xterm sees it: every colour sequence becomes the
// whole resolved state in true colour, and text meets WCAG AA (4.5:1) against what is behind it,
// bold, dim, inverse and coloured backgrounds included. The dark theme shows colours as sent.
// No DOM here.

export type Rgb = [number, number, number];

export const LIGHT_BG: Rgb = [0xfd, 0xfc, 0xff];
export const LIGHT_FG: Rgb = [0x1c, 0x1a, 0x24];
const AA = 4.5;

const hex = (text: string): Rgb => [1, 3, 5].map(at => parseInt(text.slice(at, at + 2), 16)) as Rgb;
export const cssOf = (colour: Rgb) => `#${colour.map(part => part.toString(16).padStart(2, '0')).join('')}`;

/** The 16 ANSI colours as text on a light screen, in their order. */
export const LIGHT_ANSI: Rgb[] = [
  '#1c1a24', '#b3173f', '#1a6b30', '#7a5200', '#1f4fc4', '#86289f', '#08636b', '#5d566d',
  '#69647a', '#bd2a17', '#1c7535', '#855a00', '#2f5bd6', '#9c35b8', '#0a6f79', '#35313f',
].map(hex);

const luminance = (colour: Rgb) => {
  const [r, g, b] = colour.map(part => {
    const c = part / 255;
    return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
};

export function contrast(a: Rgb, b: Rgb): number {
  const [high, low] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (high + 0.05) / (low + 0.05);
}

const mix = (from: Rgb, to: Rgb, share: number) => from.map((part, i) => Math.round(part + (to[i] - part) * share)) as Rgb;

/** The same hue and saturation at the opposite lightness. */
function turned(colour: Rgb): Rgb {
  const shift = 255 - Math.max(...colour) - Math.min(...colour);
  return colour.map(part => part + shift) as Rgb;
}

const BLACK: Rgb = [0, 0, 0];
const WHITE: Rgb = [255, 255, 255];

/** `fg`, moved towards black, or else white, until it reads on `bg`. One of the two always does. */
function readable(fg: Rgb, bg: Rgb): Rgb {
  const ends = contrast(BLACK, bg) >= AA ? [BLACK, WHITE] : [WHITE, BLACK];
  for (const end of ends) {
    for (let share = 0; share <= 1; share += 0.05) {
      const next = mix(fg, end, share);
      if (contrast(next, bg) >= AA) return next;
    }
  }
  return ends[0];
}

/** A colour of the 256 past the first 16: the cube, then the greys. */
function indexed(n: number): Rgb {
  if (n >= 232) return [8 + (n - 232) * 10, 8 + (n - 232) * 10, 8 + (n - 232) * 10];
  const at = n - 16;
  return [Math.floor(at / 36), Math.floor(at / 6) % 6, at % 6].map(step => (step ? 55 + step * 40 : 0)) as Rgb;
}

/** A colour as a program names it. */
type Named = {index: number} | {rgb: Rgb};

/** A dark background turns into a light tint of its hue; one that is light already stays. */
function background(named: Named): Rgb {
  if ('index' in named && named.index < 16) return mix(LIGHT_ANSI[named.index], LIGHT_BG, 0.82);
  const colour = 'rgb' in named ? named.rgb : indexed(named.index);
  const light = (Math.max(...colour) + Math.min(...colour)) / 510;
  return light < 0.5 ? mix(turned(colour), LIGHT_BG, 0.35) : colour;
}

/** Text: the colour as sent where it reads, else its hue at the opposite lightness. */
function foreground(named: Named, bg: Rgb): Rgb {
  if ('index' in named && named.index < 16) return readable(LIGHT_ANSI[named.index], bg);
  const colour = 'rgb' in named ? named.rgb : indexed(named.index);
  return contrast(colour, bg) >= AA ? colour : readable(turned(colour), bg);
}

type Pen = {fg: Named | null; bg: Named | null; dim: boolean; inverse: boolean; plain: Set<number>};

const blank = (): Pen => ({fg: null, bg: null, dim: false, inverse: false, plain: new Set()});
const copy = (pen: Pen): Pen => ({...pen, plain: new Set(pen.plain)});

/** The attributes passed on as they are: each code, and the code that ends it. */
const ENDS: Record<number, number[]> = {22: [1], 23: [3], 24: [4, 21], 25: [5, 6], 28: [8], 29: [9], 55: [53]};
const PLAIN = new Set([1, 3, 4, 5, 6, 8, 9, 21, 53]);

/** What one `CSI … m` does to the pen. */
function apply(pen: Pen, params: string): void {
  const parts = params.split(';');
  for (let i = 0; i < parts.length; i++) {
    const colons = parts[i].split(':').map(Number);
    const code = colons[0];
    if (code === 38 || code === 48 || code === 58) {
      let named: Named | null = null;
      if (colons.length > 1) {
        // `38:5:n`, or `38:2:…:r:g:b` with or without a colour space.
        named = colons[1] === 5 ? {index: colons[2]} : {rgb: colons.slice(-3) as Rgb};
      } else if (Number(parts[i + 1]) === 5) {
        named = {index: Number(parts[i + 2])};
        i += 2;
      } else if (Number(parts[i + 1]) === 2) {
        named = {rgb: [Number(parts[i + 2]), Number(parts[i + 3]), Number(parts[i + 4])]};
        i += 4;
      }
      if (code === 38) pen.fg = named;
      else if (code === 48) pen.bg = named;
    } else if (code === 0) Object.assign(pen, blank());
    else if (code === 4 && colons[1] === 0) pen.plain.delete(4);
    else if (PLAIN.has(code)) pen.plain.add(code);
    else if (code === 2) pen.dim = true;
    else if (code === 7) pen.inverse = true;
    else if (code === 27) pen.inverse = false;
    else if (code === 39) pen.fg = null;
    else if (code === 49) pen.bg = null;
    else if (code >= 30 && code <= 37) pen.fg = {index: code - 30};
    else if (code >= 40 && code <= 47) pen.bg = {index: code - 40};
    else if (code >= 90 && code <= 97) pen.fg = {index: code - 82};
    else if (code >= 100 && code <= 107) pen.bg = {index: code - 92};
    else {
      if (code === 22) pen.dim = false;
      for (const ended of ENDS[code] ?? []) pen.plain.delete(ended);
    }
  }
}

/** The pen as one sequence for a light screen. Dim and inverse are worked out here, not sent. */
function sequence({fg, bg, dim, inverse, plain}: Pen): string {
  let back = bg ? background(bg) : LIGHT_BG;
  let text = fg ? foreground(fg, back) : readable(LIGHT_FG, back);
  if (inverse) [text, back] = [back, readable(text, LIGHT_BG)];
  if (inverse) text = readable(text, back);
  if (dim) text = readable(mix(text, back, 0.35), back);
  const codes: (number | string)[] = [0, ...plain];
  if (fg || inverse || dim || bg) codes.push(`38;2;${text.join(';')}`);
  if (bg || inverse) codes.push(`48;2;${back.join(';')}`);
  return `\x1b[${codes.join(';')}m`;
}

// SGR; a reset (RIS, or DECSTR); the cursor saved or restored, which carries the pen with it.
const CONTROL = /\x1b\[([0-9;:]*)m|\x1bc|\x1b\[!p|\x1b([78])|\x1b\[\?1049([hl])/g;
/** A sequence cut by the end of what came: kept for the next part. */
const CUT = /\x1b(\[[0-9;:?!]*)?$/;

/** One terminal's stream, rewritten as it comes. */
export class LightColours {
  private pen = blank();
  private saved = blank();
  private alternate = blank();
  private rest = '';
  private decoder = new TextDecoder();

  reset(): void {
    this.pen = blank();
    this.saved = blank();
    this.alternate = blank();
    this.rest = '';
    this.decoder = new TextDecoder();
  }

  write(chunk: Uint8Array | string): string {
    const all = this.rest + (typeof chunk === 'string' ? chunk : this.decoder.decode(chunk, {stream: true}));
    const cut = CUT.exec(all)?.index ?? all.length;
    this.rest = all.slice(cut);
    return all.slice(0, cut).replace(CONTROL, (found: string, params?: string, cursor?: string, screen?: string) => {
      if (params !== undefined) {
        apply(this.pen, params);
        return sequence(this.pen);
      }
      if (cursor === '7') this.saved = copy(this.pen);
      else if (cursor === '8') this.pen = copy(this.saved);
      else if (screen === 'h') this.alternate = copy(this.pen);
      else if (screen === 'l') this.pen = copy(this.alternate);
      else this.pen = blank();
      return found;
    });
  }
}

const NAMES = ['black', 'red', 'green', 'yellow', 'blue', 'magenta', 'cyan', 'white'];

/** xterm's own colours for the light screen: what a cell with no colour of its own shows. */
export const LIGHT_THEME: Record<string, string> = {
  background: cssOf(LIGHT_BG),
  foreground: cssOf(LIGHT_FG),
  cursor: cssOf(LIGHT_FG),
  cursorAccent: cssOf(LIGHT_BG),
  selectionBackground: '#cfc9e2',
  ...Object.fromEntries(NAMES.flatMap((name, i) => [[name, cssOf(LIGHT_ANSI[i])], [`bright${name[0].toUpperCase()}${name.slice(1)}`, cssOf(LIGHT_ANSI[i + 8])]])),
};
