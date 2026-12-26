// xterm measures its cell, and each letter it has to space, when its font options change, and keeps
// what it found (#2311). A font that comes after that must be measured again.
import {TERM_FONT} from './fonts.ts';

/** The scripts the page has faces for, a letter of each: asking for them loads the faces. */
const SAMPLES = ['W', 'Ж'];

/** Measures `term` again once the code font is there, and whenever a font comes later; `then` runs after each. */
export function followFont(term: {options: {fontFamily?: string}}, then: () => void = () => {}) {
  let isOver = false;
  const measure = () => {
    if (isOver) return;
    // The same name again is no change to xterm.
    term.options.fontFamily = 'monospace';
    term.options.fontFamily = TERM_FONT;
    then();
  };
  // A font that does not come leaves the stand-in, which was measured already.
  void Promise.all(SAMPLES.map(sample => document.fonts.load(`12px ${TERM_FONT}`, sample))).then(measure, () => {});
  document.fonts.addEventListener('loadingdone', measure);
  return () => {
    isOver = true;
    document.fonts.removeEventListener('loadingdone', measure);
  };
}
