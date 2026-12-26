// The code font by name, for the theme and the terminal alike (#2311): the terminal once asked for a
// name no face of the page had. `theme/fleet.fonts.css` declares the faces.

/** Each font, then the system fonts that stand in for it until it comes. */
export const CODE_FONT = '"JetBrains Mono", "JetBrains Mono fallback", "Consolas fallback", "SF Mono", Monaco, Consolas, monospace';

/**
 * The same files with the line height of a system font: they have no box-drawing letters, so those
 * come from the system, and in a taller row a table's lines would have gaps.
 * A browser that cannot set the line height of a face (an older Safari) keeps the system's font.
 */
export const TERM_FONT = typeof FontFace !== 'undefined' && !('ascentOverride' in FontFace.prototype) ? 'monospace' : '"JetBrains Mono Terminal", monospace';
