/**
 * Copyright (c) 2026 Kirill Malyshev. MIT License, see LICENSE.
 *
 * The board's theme. Built on Stone: its scales, spacing and component shapes stay. It repaints
 * the colour tokens (violet-black glass with pink, mint and periwinkle in the dark mode, ink on
 * lilac paper in the light one), squares the corners, sets headings in the code face and gives
 * the board's name and page titles a coloured edge.
 *
 * A phone and a computer look alike; a finger gets 44 px to tap.
 *
 * `bun run build` makes fleet.css, fleet.js and their types from this file.
 */

import {defineTheme} from '@astryxdesign/core/theme';
import {stoneTheme} from '@astryxdesign/theme-stone/built';

declare module '@astryxdesign/core/theme' {
  interface CustomTextTypes {
    wordmark: true;
  }
}

type Pair = [light: string, dark: string];

const SCREEN = '#110f18';
const WHITE = '#ece8f4';

/** Each hue as [wash, edge, ink] on paper and on the screen. */
const FAMILIES: Record<string, {light: [string, string, string]; dark: [string, string, string]}> = {
  red: {light: ['#fbdbe3', '#f5b8c8', '#c21f4c'], dark: ['#5a1a2c', '#85263f', '#ff7d9a']},
  green: {light: ['#d2f3e8', '#a5e6d2', '#0a7a5c'], dark: ['#0f4a3c', '#176e59', '#5fe3bd']},
  blue: {light: ['#dfe1fb', '#c0c4f7', '#3f48d6'], dark: ['#23276a', '#343a99', '#a0a8ff']},
  yellow: {light: ['#f8ecc4', '#eed88c', '#7a5d0a'], dark: ['#4a3d10', '#6e5b18', '#f5d878']},
  orange: {light: ['#fbe0cf', '#f5c4a5', '#a84a1a'], dark: ['#55291a', '#7d3d26', '#ff9f78']},
  cyan: {light: ['#d2eef8', '#a5dcf0', '#0a6f8c'], dark: ['#103f50', '#185e78', '#6fd6f0']},
  teal: {light: ['#d0f0ee', '#a0e0dc', '#0a7470'], dark: ['#0f4644', '#176865', '#5fd8d0']},
  purple: {light: ['#e8defa', '#d2c0f5', '#6a3ad0'], dark: ['#34206a', '#4d3099', '#b89cff']},
  pink: {light: ['#f6dcf9', '#ecb8f2', '#9a2bb0'], dark: ['#4e1a58', '#742682', '#e58cf5']},
  gray: {light: ['#e0dce8', '#cdc8d8', '#48425a'], dark: ['#2e2939', '#464052', '#cbc5d8']},
};

const families: Record<string, Pair> = {};
for (const [hue, {light, dark}] of Object.entries(FAMILIES)) {
  families[`--color-background-${hue}`] = [light[0], dark[0]];
  families[`--color-border-${hue}`] = [light[1], dark[1]];
  families[`--color-icon-${hue}`] = [light[2], dark[2]];
  families[`--color-text-${hue}`] = [light[2], dark[2]];
}

/** A status takes one hue: its solid, its wash, and the text on each. */
function status(name: string, hue: string, solid: Pair, onSolid: Pair): Record<string, Pair> {
  const {light, dark} = FAMILIES[hue];
  return {
    [`--color-${name}`]: solid,
    [`--color-on-${name}`]: onSolid,
    [`--color-${name}-muted`]: [light[0], dark[0]],
    [`--color-on-${name}-muted`]: [light[2], dark[2]],
    [`--color-text-${name}`]: [light[2], dark[2]],
  };
}

/** The coloured edge: cyan, magenta and yellow on paper; pink, mint and periwinkle on the screen. */
const fringe = (em: number) =>
  `${-em}em ${-em * 0.4}em 0 light-dark(#3fc8e6cc, #ff4f78), ${em}em ${-em * 0.4}em 0 light-dark(#e85ad4cc, #6a78ff), 0 ${em * 0.7}em 0 light-dark(#f0c850cc, #3fdcae)`;

const MONO = 'var(--font-family-code)';
// Each font, then the system font that stands in for it until it comes (fleet.fonts.css).
const BODY = 'Figtree, "Figtree fallback", -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, Helvetica, Arial, sans-serif';
const CODE = '"JetBrains Mono", "JetBrains Mono fallback", "Consolas fallback", "SF Mono", Monaco, Consolas, monospace';
const WORDMARK = {fontFamily: MONO, letterSpacing: '-0.04em', textShadow: fringe(0.035)};

/** A finger needs 44 px: on a touch screen, and below the width of a phone whatever points. */
const FINGER = {
  // Stone rescales its type for phones, which names its own heading face again.
  tokens: {'--font-family-body': BODY, '--font-family-code': CODE, '--font-family-heading': MONO, '--size-element-sm': '44px', '--size-element-md': '44px', '--size-element-lg': '44px'},
  components: {
    // A tag is read, not tapped: its own small height, not the controls' 44 px less 8.
    token: {'size:sm': {height: '1.25rem'}, 'size:md': {height: '1.5rem'}, 'size:lg': {height: '1.75rem'}},
    // A choice in a row of them is as large as the button beside it.
    'segmented-control-item': {base: {fontSize: 'var(--text-label-size)', height: '44px'}},
    // A one-line field is a finger high too; the controls' size tokens do not reach a text area.
    'text-area-control': {base: {minHeight: '44px'}},
    // A menu's row too (#2166): it is padded, and the size tokens do not reach it.
    'dropdown-menu-item': {base: {minHeight: '44px'}},
    // A column sorted by its title is pressed there: the header of it is a finger high (#2090).
    'table-header-cell': {base: {':has(button)': {height: '44px'}}},
    // The tick's words are a finger high to press (#1964).
    'checkbox-label': {base: {display: 'flex', alignItems: 'center', minHeight: 'var(--size-element-md)'}},
  },
};

export const fleetTheme = defineTheme({
  name: 'fleet',
  extends: stoneTheme,
  tokens: {
    '--color-background-body': ['#eeebf3', SCREEN],
    '--color-background-surface': ['#faf8fd', '#191622'],
    '--color-background-card': ['#fdfcff', '#1f1b2a'],
    '--color-background-popover': ['#ffffff', '#262132'],
    '--color-background-muted': ['#e0dce8', '#322c40'],
    '--color-background-inverted': [SCREEN, WHITE],
    '--color-text-primary': [SCREEN, WHITE],
    '--color-text-secondary': ['#5d566d', '#a69fb8'],
    '--color-text-disabled': ['#c5c0d0', '#5a5468'],
    '--color-text-accent': [SCREEN, WHITE],
    '--color-icon-primary': [SCREEN, WHITE],
    '--color-icon-secondary': ['#7f788f', '#8f88a2'],
    '--color-icon-disabled': ['#c5c0d0', '#5a5468'],
    '--color-icon-accent': [SCREEN, WHITE],
    '--color-accent': [SCREEN, WHITE],
    '--color-accent-muted': ['#110f1814', '#ece8f424'],
    '--color-on-accent': ['#ffffff', SCREEN],
    '--color-on-light': [SCREEN, SCREEN],
    '--color-neutral': ['#110f180f', '#ece8f41a'],
    '--color-overlay': ['#110f1880', '#110f18cc'],
    '--color-overlay-hover': ['#110f180d', '#ece8f40f'],
    '--color-overlay-pressed': ['#110f181a', '#ece8f41f'],
    '--color-border': ['#d9d4e3', '#ece8f41f'],
    '--color-border-emphasized': ['#7f788f', '#6f6880'],
    '--color-skeleton': ['#d0cbdb', '#3a3448'],
    '--color-shadow': ['#110f181a', '#00000080'],
    ...status('success', 'green', ['#0a7a5c', '#3fdcae'], ['#ffffff', SCREEN]),
    ...status('error', 'red', ['#c21f4c', '#ff4f78'], ['#ffffff', SCREEN]),
    ...status('warning', 'yellow', ['#7a5d0a', '#f0c850'], ['#ffffff', SCREEN]),
    ...status('info', 'blue', ['#3f48d6', '#6a78ff'], ['#ffffff', SCREEN]),
    ...families,
    '--color-syntax-background': ['#eeebf3', SCREEN],
    '--color-syntax-keyword': [FAMILIES.pink.light[2], FAMILIES.pink.dark[2]],
    '--color-syntax-type': [FAMILIES.purple.light[2], FAMILIES.purple.dark[2]],
    '--color-syntax-string': [FAMILIES.green.light[2], FAMILIES.green.dark[2]],
    '--color-syntax-property': [FAMILIES.teal.light[2], FAMILIES.teal.dark[2]],
    '--color-syntax-number': [FAMILIES.orange.light[2], FAMILIES.orange.dark[2]],
    '--color-syntax-constant': [FAMILIES.orange.light[2], FAMILIES.orange.dark[2]],
    '--color-syntax-function': [FAMILIES.blue.light[2], FAMILIES.blue.dark[2]],
    '--color-syntax-tag': [FAMILIES.red.light[2], FAMILIES.red.dark[2]],
    '--color-syntax-attribute': [FAMILIES.yellow.light[2], FAMILIES.yellow.dark[2]],
    '--color-syntax-comment': ['#5d566d', '#a69fb8'],
    '--color-syntax-variable': [SCREEN, WHITE],
    '--color-syntax-operator': ['#5d566d', '#a69fb8'],
    '--color-syntax-punctuation': ['#5d566d', '#a69fb8'],
    '--color-syntax-added': ['#d2f3e880', '#0f4a3c80'],
    '--color-syntax-removed': ['#fbdbe380', '#5a1a2c80'],
    '--color-syntax-added-marker': [FAMILIES.green.light[2], FAMILIES.green.dark[2]],
    '--color-syntax-removed-marker': [FAMILIES.red.light[2], FAMILIES.red.dark[2]],
    '--font-family-body': BODY,
    '--font-family-code': CODE,
    '--font-family-heading': MONO,
    '--radius-chat': 'var(--radius-container)',
  },
  // Square corners, by the library's own setting: what is round by meaning (dots, spinner, count
  // badges) takes `--radius-full`, which this leaves.
  radius: {base: 4, multiplier: 0},
  adaptations: {
    rules: [
      {when: {pointer: 'coarse'}, value: FINGER},
      // `md` is the app shell's own mobile width. A phone takes the same colours, faces and corners
      // as a computer (#2090): a palette of its own would be tokens in this rule and nowhere else.
      {
        when: {width: {below: 'md'}},
        value: {
          tokens: FINGER.tokens,
          components: {
            ...FINGER.components,
            // The bar at the bottom: a tab's word under its icon, and no line under the chosen one.
            tab: {base: {flexDirection: 'column', justifyContent: 'center', gap: '0.125rem', height: '3.5rem', fontSize: '0.6875rem'}},
            'tab-indicator': {base: {display: 'none'}},
          },
        },
      },
    ],
  },
  components: {
    // Stone's buttons are pills, and so is the send button: they take the corner setting instead.
    button: {
      base: {borderRadius: 'var(--radius-element)'},
      // A key cap inside takes the button's ink, else it cannot be read.
      'variant:primary': {'--color-text-primary': 'var(--color-on-accent)'},
    },
    // Somebody waits for the operator: the Inbox's count, strong where the theme's own tags are
    // faint. The one place the board asks for the error badge.
    badge: {'variant:error': {backgroundColor: 'var(--color-error)', color: 'var(--color-on-error)'}},
    'chat-send-button': {base: {borderRadius: 'var(--radius-element)'}},
    // The message field has an edge before anything is typed: inside its own box, as a phone's
    // screen clips what stands outside it.
    'chat-composer': {base: {borderRadius: 'var(--radius-chat)', border: 'var(--border-width) solid var(--color-border)'}},
    // A window has an edge against the dimmed page, in the dark too.
    // A window comes in over 150 ms: the library's own entrance, which also holds a finger's taps
    // until it ends.
    dialog: {base: {border: 'var(--border-width) solid light-dark(var(--color-border), var(--color-border-emphasized))', '--duration-medium-max': '150ms'}},
    'tab-indicator': {base: {borderRadius: 'var(--radius-element)'}},
    'resize-handle-pill': {base: {borderRadius: 'var(--radius-element)'}},
    // SideNavHeading takes its label as a string, so the face goes on the root
    // and the label inherits it.
    'side-nav-heading': {base: WORDMARK},
    heading: {
      base: {letterSpacing: '-0.03em'},
      'level:1': {textShadow: fringe(0.022)},
    },
    // The one checkbox is the tick under an answer's field (#1964): it reads as an aside.
    'checkbox-label': {base: {fontSize: 'var(--text-supporting-size)', fontWeight: 'var(--font-weight-normal)'}},
    // A long address breaks wherever it has to (Text's `wordBreak` acts only with `maxLines`).
    // A link is inline, not a flex box, so its new-tab mark follows the last character.
    link: {base: {display: 'inline', overflowWrap: 'anywhere'}},
    // <Text type="wordmark">, for the name standing on its own.
    text: {
      base: {overflowWrap: 'anywhere'},
      'type:wordmark': {
        ...WORDMARK,
        fontSize: 'var(--font-size-2xl)',
        fontWeight: 'var(--font-weight-bold)',
        lineHeight: 'var(--text-large-leading)',
      },
    },
  },
});
