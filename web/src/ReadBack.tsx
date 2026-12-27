// A pane's recent output (#1465): read from the hub and scrolled here, as the live screen has no
// scrollback of its own. `ReadBar` is what stands over it while reading back.
import {useEffect, useRef, useState, type RefObject} from 'react';
import {ArrowDown, ArrowDownToLine, ArrowUp, Search, X} from 'lucide-react';
import {Button} from '@astryxdesign/core/Button';
import {IconButton} from '@astryxdesign/core/IconButton';
import {HStack, StackItem} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import {TextInput} from '@astryxdesign/core/TextInput';
import type {TermCode} from './loadTerm.ts';
import {typed, type Input} from './panes.ts';
import {LightColours} from './termColors.ts';
import {followFont} from './termFont.ts';

export type Find = (query: string, step: -1 | 1) => void;

type Props = {
  code: TermCode;
  text: string;
  cols: number;
  fontSize: number;
  look: object;
  isLight: boolean;
  prepare: (term: InstanceType<TermCode['Terminal']>, code: TermCode) => void;
  find: RefObject<Find | null>;
  /** A key typed into what is read back is the pane's. */
  onType: (input: Input) => void;
  quiet: (term: InstanceType<TermCode['Terminal']>) => void;
  keys: (term: {hasSelection: () => boolean}) => (event: KeyboardEvent) => boolean;
};

export function History({code, text, cols, fontSize, look, isLight, prepare, find, onType, keys, quiet}: Props) {
  const host = useRef<HTMLDivElement>(null);
  const term = useRef<InstanceType<TermCode['Terminal']> | null>(null);
  const typing = useRef(onType);
  typing.current = onType;
  useEffect(() => {
    const made = new code.Terminal({...look, cols, rows: 24, fontSize, scrollback: 5000, convertEol: true});
    prepare(made, code);
    // What is written to it asks no answers of this terminal, so all it says was typed.
    quiet(made);
    made.attachCustomKeyEventHandler(keys(made));
    made.onData(data => typing.current(typed(data)));
    const search = new code.SearchAddon();
    made.loadAddon(search);
    made.open(host.current!);
    const unfollow = followFont(made);
    term.current = made;
    find.current = (query, step) => {
      if (!(step < 0 ? search.findPrevious(query) : search.findNext(query))) return;
      const at = made.getSelectionPosition();
      const box = host.current!.parentElement!;
      // The terminal is as tall as what it holds: the box around it is what scrolls.
      if (at) box.scrollTop = (at.start.y * host.current!.offsetHeight) / made.rows - box.clientHeight / 2;
    };
    return () => {
      find.current = null;
      unfollow();
      made.dispose();
    };
  }, [code, look, cols, fontSize, prepare, find, keys, quiet]);
  useEffect(() => {
    const made = term.current!;
    made.resize(cols, 24);
    made.write(`\x1bc${isLight ? new LightColours().write(text) : text}`, () => {
      // As tall as what it holds, so the box around it scrolls it: xterm 6 does not scroll by finger.
      made.resize(cols, made.buffer.active.length);
      const box = host.current?.parentElement;
      if (box) box.scrollTop = box.scrollHeight;
    });
  }, [code, look, cols, fontSize, text, isLight]);
  return <div ref={host} data-read="" />;
}

type BarProps = {
  find: RefObject<Find | null>;
  isFinding: boolean;
  setFinding: (isFinding: boolean) => void;
  onLive: () => void;
};

export function ReadBar({find, isFinding, setFinding, onLive}: BarProps) {
  const [query, setQuery] = useState('');
  const field = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (isFinding) field.current?.focus();
  }, [isFinding]);
  const look = (step: -1 | 1) => query && find.current?.(query, step);
  return (
    // A press of its buttons leaves the focus on the terminal.
    <HStack gap={1} vAlign="center" wrap="wrap" data-read-bar="" onMouseDown={event => (event.target as HTMLElement).closest('input') || event.preventDefault()}>
      <Text weight="semibold">Reading back</Text>
      {isFinding ? (
        <>
          <TextInput
            ref={field}
            size="sm"
            label="Find"
            isLabelHidden
            value={query}
            onChange={setQuery}
            onKeyDown={event => {
              if (event.key === 'Escape') {
                event.stopPropagation();
                setFinding(false);
              }
              // From the end, where reading starts, Enter goes up.
              if (event.key === 'Enter' && !event.nativeEvent.isComposing) look(event.shiftKey ? 1 : -1);
            }}
          />
          <IconButton size="sm" variant="ghost" label="Previous match" icon={<ArrowUp size={16} />} onClick={() => look(-1)} />
          <IconButton size="sm" variant="ghost" label="Next match" icon={<ArrowDown size={16} />} onClick={() => look(1)} />
          <IconButton size="sm" variant="ghost" label="Close find" icon={<X size={16} />} onClick={() => setFinding(false)} />
        </>
      ) : (
        <Button size="sm" variant="ghost" label="Find" icon={<Search size={16} />} onClick={() => setFinding(true)} />
      )}
      <StackItem size="fill">
        <HStack hAlign="end">
          <Button size="sm" variant="secondary" label="Jump to live" icon={<ArrowDownToLine size={16} />} onClick={onLive} />
        </HStack>
      </StackItem>
    </HStack>
  );
}
