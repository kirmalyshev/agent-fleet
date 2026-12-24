import '@astryxdesign/core/reset.css';
import '@astryxdesign/core/astryx.css';
import './theme/fleet.css';
import './theme/fleet.fonts.css';
import {useState} from 'react';
import {createRoot} from 'react-dom/client';
import {Theme, type ThemeMode} from '@astryxdesign/core/theme';
import {App} from './App.tsx';
import {refuseStrayDrops} from './Attach.tsx';
import {APPEARANCE, load, save} from './storage.ts';
import {fleetTheme} from './theme/fleet.js';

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
      <App onAppearance={choose} />
    </Theme>
  );
}

refuseStrayDrops();
createRoot(document.getElementById('root')!).render(<Page />);
