import '@astryxdesign/core/reset.css';
import '@astryxdesign/core/astryx.css';
import './theme/fleet.css';
import './theme/fleet.fonts.css';
import {useEffect, useState} from 'react';
import {createRoot} from 'react-dom/client';
import {AppShell} from '@astryxdesign/core/AppShell';
import {Center} from '@astryxdesign/core/Center';
import {LayerProvider} from '@astryxdesign/core/Layer';
import {Text} from '@astryxdesign/core/Text';
import {Theme, type ThemeMode} from '@astryxdesign/core/theme';
import {App} from './App.tsx';
import {PageDrop} from './Attach.tsx';
import type {LinkFailure} from './SignIn.tsx';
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
  // Undefined while a one-time code is swapped, null once there is nothing to say about one.
  const [linkFailure, setLinkFailure] = useState<LinkFailure | null | undefined>(window.signingIn ? undefined : null);
  useEffect(() => void window.signingIn?.then(failure => setLinkFailure(failure ?? null)), []);
  return (
    <Theme theme={fleetTheme} mode={mode}>
      <LayerProvider toast={TOASTS}>
        {linkFailure === undefined ? (
          // The sign-in page's own ground, so that it does not flash when that page follows.
          <AppShell variant="wash" mobileNav={false}>
            <Center axis="both" height="100%">
              <Text color="secondary">Connecting…</Text>
            </Center>
          </AppShell>
        ) : (
          <>
            <App onAppearance={choose} linkFailure={linkFailure} />
            <PageDrop />
          </>
        )}
      </LayerProvider>
    </Theme>
  );
}

declare global {
  interface Window {
    /** Set by index.html while a one-time code is swapped for the token. */
    signingIn?: Promise<LinkFailure | undefined>;
  }
}

createRoot(document.getElementById('root')!).render(<Page />);
