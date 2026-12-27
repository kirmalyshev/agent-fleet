// The terminal's own code, built to a file of its own that the hub serves and the page loads when a
// pane is first shown (#1767): `loadTerm.ts`. Nothing else imports a value from xterm.
import styles from '@xterm/xterm/css/xterm.css?inline';

export {SearchAddon} from '@xterm/addon-search';
export {Unicode11Addon} from '@xterm/addon-unicode11';
export {Terminal} from '@xterm/xterm';

const style = document.createElement('style');
// What a program printed, not the sign the font would draw for two of its letters (`!=`, `=>`).
style.textContent = `${styles}\n.xterm-rows { font-variant-ligatures: none; }`;
document.head.append(style);
