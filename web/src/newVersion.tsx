// A new version of this page is ready (#1963). The hub writes this page's name into it and names
// the page it serves now with every `/board` answer (`Board-Page`). Nothing here refreshes alone.
import {useEffect, useState, useSyncExternalStore} from 'react';
import {Button} from '@astryxdesign/core/Button';
import {Icon} from '@astryxdesign/core/Icon';
import {IconButton} from '@astryxdesign/core/IconButton';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import {VisuallyHidden} from '@astryxdesign/core/VisuallyHidden';
import {RefreshCw} from 'lucide-react';
import {useAnswers, useKept} from './inboxStore.ts';
import {keptTyping} from './paneMemory.ts';
import {uploads} from './upload.ts';

const READY = 'A new version is ready.';
const OLD = `${READY.slice(0, -1)}, but this browser still gets the old page. Close this tab and open the board again.`;

/** The name this tab last pressed Refresh for. */
const ASKED = 'agent-fleet-page-refresh';

/** This page's name; empty under the dev server, which writes none. */
const mine = () => {
  const name = document.querySelector<HTMLMetaElement>('meta[name="board-page"]')?.content ?? '';
  return name.startsWith('__') ? '' : name;
};

const session = {
  get: () => {
    try {
      return sessionStorage.getItem(ASKED);
    } catch {
      return null;
    }
  },
  forget: () => {
    try {
      sessionStorage.removeItem(ASKED);
    } catch {
      // As below: nothing was kept.
    }
  },
  set: (name: string) => {
    try {
      sessionStorage.setItem(ASKED, name);
    } catch {
      // Without it a copy that stays old is offered again, at a press only.
    }
  },
};

const keepsDrafts = () => {
  try {
    localStorage.setItem(ASKED, '');
    localStorage.removeItem(ASKED);
    return true;
  } catch {
    return false;
  }
};

export type NewVersion = {
  /** `null`: the page is the hub's, or the hub names none. `old`: Refresh brought the old copy. */
  state: 'ready' | 'old' | null;
  text: string;
  isHeld: boolean;
  refresh: () => void;
};

export function useNewVersion(served: string | null): NewVersion {
  const [isUnreachable, setUnreachable] = useState(false);
  const uploading = useSyncExternalStore(uploads.subscribe, uploads.count) > 0;
  const isAnswering = Object.values(useAnswers()).some(a => a.phase === 'saving' || a.phase === 'withdrawing');
  const isTypingKept = useSyncExternalStore(keptTyping.subscribe, keptTyping.count) > 0;
  const isSending = Object.values(useKept().cards).some(card => card.send?.at === 'sending') || isTypingKept;
  const own = mine();
  // This page is the served one: an earlier press is done with, also for that name later.
  useEffect(() => {
    if (own && served === own) session.forget();
  }, [own, served]);
  const state = !own || !served || served === own ? null : session.get() === served ? 'old' : 'ready';
  // What a refresh now would lose.
  const underWay = uploading ? 'a file is still uploading' : isAnswering ? 'an answer is still on its way' : isSending ? 'a message is still on its way' : null;
  const text =
    state === 'old'
      ? OLD
      : underWay
        ? `A new version is ready. Refresh waits: ${underWay}.`
        : isUnreachable
          ? 'A new version is ready. The hub is unreachable, so try again.'
          : state && !keepsDrafts()
            ? 'A new version is ready. This browser keeps no drafts: a refresh loses what you typed.'
            : READY;
  const refresh = () => {
    setUnreachable(false);
    // Past whatever copy the browser holds, and only with a hub there: a reload without one
    // leaves the browser's error page instead of the board.
    fetch(location.pathname + location.search, {cache: 'reload', signal: AbortSignal.timeout(30_000)}).then(
      reply => {
        if (!reply.ok) return setUnreachable(true);
        session.set(served!);
        location.reload();
      },
      () => setUnreachable(true),
    );
  };
  return {state, text, isHeld: underWay !== null, refresh};
}

const isTyping = () => !!document.activeElement?.matches('input, textarea, [contenteditable]:not([contenteditable="false"])');

/** `true` from the first moment `is` holds while no field has the focus, so none moves under it. */
export function useOnceCalm(is: boolean) {
  const [isShown, setShown] = useState(false);
  useEffect(() => {
    if (!is) return setShown(false);
    if (isShown) return;
    const look = () => void setTimeout(() => !isTyping() && setShown(true));
    look();
    document.addEventListener('focusout', look);
    return () => document.removeEventListener('focusout', look);
  }, [is, isShown]);
  return is && isShown;
}

/** The line and its button. `isTouch`: on a phone, with a target of 44 px. */
export function VersionLine({version: {state, text, isHeld, refresh}, isTouch}: {version: NewVersion; isTouch?: boolean}) {
  if (!state) return null;
  return (
    <HStack gap={2} vAlign="center" paddingInline={3} paddingBlock={1} data-new-version="">
      <StackItem size="fill" style={{minWidth: 0}}>
        <Text type="supporting">{text}</Text>
      </StackItem>
      {state === 'ready' && <Button size="sm" label="Refresh" isDisabled={isHeld} onClick={refresh} style={isTouch ? {height: 44, alignItems: 'center'} : undefined} />}
    </HStack>
  );
}

/** In the side menu's foot, where it moves nothing of the page. Folded, the menu has room for an icon. */
export function VersionInMenu({version, isFolded}: {version: NewVersion; isFolded: boolean}) {
  const {state, text, isHeld, refresh} = version;
  if (!state) return null;
  if (!isFolded) {
    return (
      // Under its words: beside them the menu cuts the button's label off.
      <VStack gap={2} hAlign="start" padding={2} data-new-version="">
        <Text type="supporting">{text}</Text>
        {state === 'ready' && <Button size="sm" label="Refresh" isDisabled={isHeld} onClick={refresh} />}
      </VStack>
    );
  }
  return (
    <IconButton label={text} tooltip={text} variant="ghost" size="sm" icon={<Icon icon={RefreshCw} />} isDisabled={state === 'old' || isHeld} onClick={refresh} />
  );
}

/**
 * Said once, politely: it stays mounted over every tab, and its words are of `state` alone. What
 * Refresh waits for comes and goes with every press, and would be read out each time.
 */
export function VersionSaid({version: {state}}: {version: NewVersion}) {
  return (
    <VisuallyHidden as="div" role="status">
      {state === 'old' ? OLD : state ? READY : ''}
    </VisuallyHidden>
  );
}
