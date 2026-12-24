import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Caps} from './KeyHint.tsx';

/** The key that sends, shown on a Send button; a phone has no such key (#1504). */
export function useSendKey() {
  return useAppShellMobile().isMobile ? undefined : <Caps keys="mod+enter" />;
}
