// The board's keys (#1560): one handler over the table in `keys.ts`, the command menu and the list.
import {useEffect, useLayoutEffect, useMemo, useRef, useState} from 'react';
import {useTheme} from '@astryxdesign/core/theme';
import type {LucideIcon} from 'lucide-react';
import type {Tab} from './address.ts';
import type {Board} from './board.ts';
import {TextInput} from '@astryxdesign/core/TextInput';
import {Waiting as LateWindow} from './Late.tsx';
import {useLate} from './loadLate.ts';
import {commands, first, search, type Command} from './commands.ts';
import {FILTER} from './Filter.tsx';
import {setFilter} from './inboxStore.ts';
import {KeyList} from './KeyList.tsx';
import {hasMessageField} from './composing.ts';
import {read, type Does, type Focus, type Waiting} from './keys.ts';
import {marker} from './mark.ts';
import {openStartNew} from './StartNew.tsx';
import {tabAddress} from './taskView.ts';

/** What Panes offers the keys while it is on the page: its agents for the command menu. */
export type Talk = {agents: {key: string; name: string; detail?: string}[]; go: (key: string) => void};
let talk: Talk | null = null;
export const offerTalk = (offered: Talk) => {
  talk = offered;
  return () => void (talk === offered && (talk = null));
};

let opener: ((panel: 'menu' | 'help') => void) | undefined;
/** The command menu or the list of keys, for a chord Panes took before its terminal. */
export const openPanel = (panel: 'menu' | 'help') => opener?.(panel);

function focusOf(target: EventTarget | null): Focus {
  const element = target instanceof Element ? target : null;
  if (element?.closest('.xterm')) return 'terminal';
  // The place of a terminal that went (`Panes.tsx`): what is typed there is not the page's keys.
  if (element?.matches('[data-keeps-keys]')) return 'field';
  // A dialog's own keys, Esc among them, come before anything under it.
  if (document.querySelector('dialog[open]')) return 'dialog';
  // A dialog on its way out still holds the focus: the key is the page's already.
  if (element?.closest('dialog:not([open])')) return 'page';
  return element?.closest('input, textarea, select, [contenteditable]:not([contenteditable="false"]), [role="combobox"], [role="listbox"], [role="menu"], [role="slider"], [role="separator"], [role="radiogroup"], [role="tablist"]') ? 'field' : 'page';
}

export function BoardKeys({
  board,
  views,
  onAppearance,
  onSignOut,
}: {
  board: Board | null;
  views: Record<Tab, {label: string; icon: LucideIcon}>;
  onAppearance: (mode: 'light' | 'dark') => void;
  onSignOut: () => void;
}) {
  const [open, setOpen] = useState<'menu' | 'help' | null>(null);
  // Nothing of either is on the page until first asked for.
  const [used, setUsed] = useState({menu: false, help: false});
  if (open && !used[open]) setUsed({...used, [open]: true});
  const nextMode = useTheme().mode === 'dark' ? 'light' : 'dark';

  useEffect(() => {
    opener = setOpen;
    return () => void (opener = undefined);
  }, []);

  const [mark] = useState(marker);
  useLayoutEffect(() => mark.keep(), [board, mark]);

  /** `false`: nothing to do it to, so the key is left alone. */
  const act = (does: Does): boolean => {
    if (does.kind === 'menu' || does.kind === 'help') setOpen(was => (was === does.kind ? null : does.kind));
    else if (does.kind === 'start') openStartNew();
    else if (does.kind === 'go') location.hash = tabAddress(does.tab);
    else if (does.kind === 'filter') {
      const field = document.querySelector<HTMLInputElement>(FILTER);
      field?.focus();
      field?.select();
    } else if (does.kind === 'move') return mark.move(does.step);
    else if (does.kind === 'open') return mark.open();
    else {
      mark.drop();
      (document.activeElement as HTMLElement | null)?.blur();
    }
    return true;
  };

  // One listener for the page's life: a waiting `G` survives a poll that redraws the board.
  const latest = useRef(act);
  latest.current = act;
  useEffect(() => {
    let waiting: Waiting = null;
    const isMac = /Mac|iPhone|iPad/.test(navigator.platform);
    const onKey = (event: KeyboardEvent) => {
      // Something nearer the focus has taken it.
      if (event.defaultPrevented) return;
      const focus = focusOf(event.target);
      const said = read(event, focus, waiting, Date.now(), isMac);
      waiting = said.waiting;
      if (!said.isTaken) return;
      if (said.does && !latest.current(said.does)) return;
      event.preventDefault();
      // The terminal would send it to the program.
      if (focus === 'terminal') event.stopPropagation();
    };
    // A terminal takes its keys before they bubble, so its way out is read on the way in.
    const onTerminalKey = (event: KeyboardEvent) => focusOf(event.target) === 'terminal' && onKey(event);
    const onPageKey = (event: KeyboardEvent) => focusOf(event.target) !== 'terminal' && onKey(event);
    // The pointer and another tab end a waiting `G` and the mark.
    const forget = () => {
      waiting = null;
      mark.drop();
    };
    document.addEventListener('keydown', onTerminalKey, true);
    document.addEventListener('keydown', onPageKey);
    document.addEventListener('pointerdown', forget, true);
    window.addEventListener('hashchange', mark.drop);
    return () => {
      document.removeEventListener('keydown', onTerminalKey, true);
      document.removeEventListener('keydown', onPageKey);
      document.removeEventListener('pointerdown', forget, true);
      window.removeEventListener('hashchange', mark.drop);
    };
  }, [mark]);

  const all = useMemo(() => (open === 'menu' ? commands(board, views, nextMode, talk?.agents) : []), [open, board, views, nextMode]);

  // The menu is in the late file. Until it is there a field takes the keys, and an Enter is kept.
  const {late, error} = useLate(open === 'menu');
  const [typed, setTyped] = useState('');
  const [isEntered, setEntered] = useState(false);
  useEffect(() => {
    if (open !== 'menu') {
      setTyped('');
      setEntered(false);
    }
  }, [open]);

  const run = ({go}: Command) => {
    setOpen(null);
    // After the dialog has given the focus back, so it does not take it from where this goes.
    setTimeout(() => {
      if (go.kind === 'theme') onAppearance(nextMode);
      else if (go.kind === 'sign-out') onSignOut();
      else if (go.kind === 'tab') location.hash = tabAddress(go.tab);
      else if (go.kind === 'talk') talk?.go(go.key);
      else if (go.kind === 'question') {
        setFilter('');
        location.hash = `inbox/${encodeURIComponent(go.id)}`;
      } else {
        setFilter(go.kind === 'agent' ? go.name : go.code);
        location.hash = go.kind === 'agent' ? 'agents' : 'tasks';
      }
    });
  };

  useEffect(() => {
    if (!late || !isEntered) return;
    setEntered(false);
    const hit = (typed ? search(all, typed) : first(all))[0];
    if (hit) run(hit);
  });

  return (
    <>
      {used.menu &&
        (late ? (
          <late.CommandMenu isOpen={open === 'menu'} onOpenChange={is => setOpen(is ? 'menu' : null)} all={all} icons={views} onRun={run} start={typed} />
        ) : (
          open === 'menu' && (
            <LateWindow what="the menu" error={error} onClose={() => setOpen(null)}>
              <TextInput label="Search the board" hasAutoFocus value={typed} onChange={setTyped} onKeyDown={event => event.key === 'Enter' && !event.repeat && setEntered(true)} />
            </LateWindow>
          )
        ))}
      {used.help && <KeyList isOpen={open === 'help'} hasField={hasMessageField(!!board?.pane_message_field)} onOpenChange={is => setOpen(is ? 'help' : null)} />}
    </>
  );
}
