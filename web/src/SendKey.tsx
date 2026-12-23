import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Kbd} from '@astryxdesign/core/Kbd';

/** The key that sends, shown on a Send button; a phone has no such key (#1504). */
export function useSendKey() {
  return useAppShellMobile().isMobile ? undefined : <Kbd keys="mod+enter" />;
}
