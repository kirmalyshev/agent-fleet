import '@astryxdesign/core/reset.css';
import '@astryxdesign/core/astryx.css';
import './theme/fleet.css';
import './theme/fleet.fonts.css';
import {useState} from 'react';
import {createRoot} from 'react-dom/client';
import {LayerProvider} from '@astryxdesign/core/Layer';
import {Theme, type ThemeMode} from '@astryxdesign/core/theme';
import {App} from './App.tsx';
import {PageDrop} from './Attach.tsx';
import {APPEARANCE, load, save} from './storage.ts';
import {fleetTheme} from './theme/fleet.js';

/**
 * Toasts at the top centre, as ChatGPT has them, where they cover no composer. The library has no
 * centre place: the region starts half a toast's width left of the middle and ends as far right. Its
 * type says numbers; the value goes into a style as it is.
 */
const SIDE = 'max(0px, calc(50vw - 216px))' as unknown as number;
const TOASTS = {position: 'topStart', inset: {start: SIDE, end: SIDE}} as const;

function Page() {
  const [mode, setMode] = useState<ThemeMode>(() => {
    const stored = load(APPEARANCE);
    return stored === 'light' || stored === 'dark' ? stored : 'system';
  });
  const choose = (next: 'light' | 'dark') => {
    save(APPEARANCE, next);
    setMode(next);
  };
  return (
    <Theme theme={fleetTheme} mode={mode}>
      <LayerProvider toast={TOASTS}>
        <App onAppearance={choose} />
        <PageDrop />
      </LayerProvider>
    </Theme>
  );
}

declare global {
  interface Window {
    /** Set by index.html while a one-time code is swapped for the token. */
    signingIn?: Promise<unknown>;
  }
}

const root = createRoot(document.getElementById('root')!);
const draw = () => root.render(<Page />);
if (window.signingIn) void window.signingIn.then(draw);
else draw();
