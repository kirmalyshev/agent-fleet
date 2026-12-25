// The one part every field that writes to an agent has (#1713): ChatGPT's composer, of the UI
// library's parts. One box with the files on top, the text, then `+` and the send button; paste,
// and a drop anywhere on the page. The terminal, which has no text box, takes the menu and the tiles.
import {useEffect, useLayoutEffect, useRef, useState, type ComponentProps, type CSSProperties, type ReactNode, type RefObject} from 'react';
import {ChatComposer, ChatSendButton} from '@astryxdesign/core/Chat';
import {Card} from '@astryxdesign/core/Card';
import {DropdownMenu} from '@astryxdesign/core/DropdownMenu';
import {Icon} from '@astryxdesign/core/Icon';
import {IconButton} from '@astryxdesign/core/IconButton';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Lightbox} from '@astryxdesign/core/Lightbox';
import {Overlay} from '@astryxdesign/core/Overlay';
import {Spinner} from '@astryxdesign/core/Spinner';
import {Heading, Text} from '@astryxdesign/core/Text';
import {Thumbnail} from '@astryxdesign/core/Thumbnail';
import {useToast} from '@astryxdesign/core/Toast';
import {FileText, Paperclip, Plus, X} from 'lucide-react';
import {composed, isUploading, parsed, type Attached, type SentFile} from './attach.ts';
import {NEW_TASK, attachFiles, detachFile, useKept} from './inboxStore.ts';
import {openStartNew} from './opener.ts';
import {TOKEN, load} from './storage.ts';
import {pictureOf} from './upload.ts';

/** A bare field: the composer's box around it is what is seen. It grows with the text. */
export const FIELD: CSSProperties & {fieldSizing: 'content'} = {
  fieldSizing: 'content',
  width: '100%',
  maxHeight: '12lh',
  padding: 0,
  border: 0,
  outline: 'none',
  resize: 'none',
  background: 'transparent',
  color: 'var(--color-text-primary)',
  font: 'inherit',
  // 16 px keeps a phone from zooming in.
  fontSize: 16,
  lineHeight: 1.5,
};

/** ChatGPT's corners and round send button, by the library's own radius variables. */
const ROUND = {'--radius-chat': '28px', '--radius-inner': '12px', '--radius-element': '12px', '--radius-container': '12px'} as CSSProperties;
export const ROUND_SEND: CSSProperties = {borderRadius: '50%'};

/**
 * One thin quiet line round the box, which darkens where the library would draw its focus ring, on
 * the same pixels: one frame, and the focus still seen. What is in the box keeps the board's ring.
 */
const FRAME = {boxShadow: '0 0 0 1px var(--color-border)', borderRadius: 'var(--radius-chat)'} as CSSProperties;
const QUIET_RING = {'--focus-outline-width': '1px', '--focus-outline-color': 'var(--color-text-secondary)', '--focus-outline-offset': '0px'} as CSSProperties;
const Ringed = ({children}: {children: ReactNode}) => (
  <div style={{display: 'contents', '--focus-outline-width': '2px', '--focus-outline-color': 'var(--color-accent)', '--focus-outline-offset': '2px'} as CSSProperties}>{children}</div>
);

/** `+` and its menu, which opens the system's file window. */
export function PlusMenu({add, isDisabled}: {add: (files: File[]) => void; isDisabled?: boolean}) {
  const input = useRef<HTMLInputElement>(null);
  return (
    <>
      <DropdownMenu
        placement="above"
        renderTrigger={trigger => <IconButton {...trigger} label="Add files" size="sm" variant="ghost" isDisabled={isDisabled} icon={<Icon icon={Plus} />} />}
        items={[{label: 'Add photos & files', icon: <Paperclip size={16} />, onClick: () => input.current?.click()}]}
      />
      <input
        ref={input}
        type="file"
        multiple
        hidden
        onChange={event => {
          add([...(event.target.files ?? [])]);
          // The same file may be picked again.
          event.target.value = '';
        }}
      />
    </>
  );
}

/** The x in a tile's upper corner: a small solid dark circle, seen on any picture and theme. */
function CornerRemove({name, onRemove}: {name: string; onRemove: () => void}) {
  return (
    <IconButton
      label={`Remove ${name}`}
      size="sm"
      variant="ghost"
      icon={<Icon icon={X} size="xsm" color="inherit" />}
      onClick={onRemove}
      style={{position: 'absolute', top: 4, insetInlineEnd: 4, width: 20, height: 20, minWidth: 0, minHeight: 0, padding: 0, borderRadius: '50%', background: '#000', color: '#fff', boxShadow: '0 0 0 1px #fff'}}
    />
  );
}

const KINDS: Record<string, string> = {md: 'Markdown', markdown: 'Markdown', json: 'JSON', csv: 'CSV', log: 'Log', yaml: 'YAML', yml: 'YAML'};
/** What a text file is, by its given name. */
const kindOf = (name: string) => KINDS[name.slice(name.lastIndexOf('.') + 1).toLowerCase()] ?? 'Text';

/** A file that is not a picture: its icon, name and kind, and the x where it can still be taken out. */
function FileTile({name, isLoading, onRemove}: {name: string; isLoading?: boolean; onRemove?: () => void}) {
  return (
    <div style={{position: 'relative'}}>
      <Card padding={2} maxWidth={260} height={64} style={{border: '1px solid var(--color-border)', boxSizing: 'border-box'}}>
        <HStack gap={2} vAlign="center" style={{height: '100%', ...(onRemove && {paddingInlineEnd: 24})}}>
          <div style={{display: 'grid', placeItems: 'center', flexShrink: 0, width: 40, height: 40, borderRadius: 8, background: '#3f48d6', color: '#fff'}}>
            {isLoading ? <Spinner size="sm" shade="onMedia" aria-label={`Uploading ${name}`} /> : <Icon icon={FileText} color="inherit" />}
          </div>
          <VStack gap={0} style={{minWidth: 0}}>
            <Text weight="semibold" maxLines={1} hasTruncateTooltip="below">
              {name}
            </Text>
            <Text type="supporting" color="secondary">
              {kindOf(name)}
            </Text>
          </VStack>
        </HStack>
      </Card>
      {onRemove && <CornerRemove name={name} onRemove={onRemove} />}
    </div>
  );
}

/** A picture's square: a click opens it large. */
function PictureTile({name, src, isLoading, onRemove}: {name: string; src?: string; isLoading?: boolean; onRemove?: () => void}) {
  const [isOpen, setOpen] = useState(false);
  return (
    <div style={{position: 'relative'}}>
      <Thumbnail src={src} alt={name} label={name} isLoading={isLoading} onClick={src ? () => setOpen(true) : undefined} />
      {onRemove && <CornerRemove name={name} onRemove={onRemove} />}
      {isOpen && src && <Lightbox isOpen onOpenChange={setOpen} media={{src, alt: name}} />}
    </div>
  );
}

const Row = ({children}: {children: ReactNode}) => (
  // One line that scrolls sideways; the padding leaves room for a focus ring.
  <HStack gap={2} wrap="nowrap" vAlign="start" role="list" aria-label="Attached files" style={{overflowX: 'auto', padding: 2}}>
    {children}
  </HStack>
);

const Item = ({phase, children}: {phase?: string; children: ReactNode}) => (
  <div role="listitem" data-attached={phase} style={{flexShrink: 0}}>
    {children}
  </div>
);

/** The files of a field that has not been sent. */
export function Tiles({files, onRemove}: {files: Attached[]; onRemove: (file: Attached) => void}) {
  return (
    <Row>
      {files.map(file => {
        const props = {name: file.label, isLoading: file.phase === 'uploading', onRemove: () => onRemove(file)};
        return (
          <Item key={file.key} phase={file.phase}>
            {file.isPicture ? <PictureTile {...props} src={pictureOf(file.key)} /> : <FileTile {...props} />}
          </Item>
        );
      })}
    </Row>
  );
}

/** A file that was refused or failed says why in a toast, and its tile goes. */
export function useFailedFiles(files: Attached[] | undefined, remove: (file: Attached) => void) {
  const toast = useToast();
  useEffect(() => {
    for (const file of files ?? []) {
      if (file.phase !== 'failed') continue;
      // After this turn: at a page's first draw the toasts' own box is not listening yet.
      setTimeout(() => toast({body: `${file.label} was not uploaded: ${file.error}.`, type: 'error', uniqueID: file.key, isAutoHide: true, autoHideDuration: 6000}));
      remove(file);
    }
  });
}

/** `file` → blob URL: an <img> cannot send the token. */
const blobs = new Map<string, string>();

function SentPicture({name, file}: SentFile) {
  const [src, setSrc] = useState(blobs.get(file));
  useEffect(() => {
    if (blobs.has(file)) return;
    let isGone = false;
    void fetch(`/files/${file}`, {headers: {Authorization: `Bearer ${load(TOKEN)}`}}).then(
      async reply => {
        if (!reply.ok) return;
        blobs.set(file, URL.createObjectURL(await reply.blob()));
        if (!isGone) setSrc(blobs.get(file));
      },
      () => {},
    );
    return () => void (isGone = true);
  }, [file]);
  return <PictureTile name={name} src={src} />;
}

/** The files of a sent text, above it, as the same tiles. */
export function SentFiles({text}: {text: string}) {
  const {files} = parsed(text);
  if (!files.length) return null;
  return (
    <Row>
      {files.map(file => (
        <Item key={file.file}>{file.isPicture ? <SentPicture {...file} /> : <FileTile name={file.name} />}</Item>
      ))}
    </Row>
  );
}

type Target = {box: RefObject<HTMLElement | null>; add: (files: File[]) => void};
const targets = new Set<Target>();

/** `box` takes what is dropped on its card, or with the focus in it. */
export function useDropTarget(box: RefObject<HTMLElement | null>, add: (files: File[]) => void) {
  const now = useRef(add);
  now.current = add;
  useEffect(() => {
    const target = {box, add: (files: File[]) => now.current(files)};
    targets.add(target);
    return () => void targets.delete(target);
  }, [box]);
}

/** An open window's field, else the one of the card under the pointer, else of the one in focus, else Start new. */
function drop(under: Node, files: File[]) {
  const dialog = document.querySelector('dialog[open]');
  const open = [...targets].filter(target => target.box.current && (!dialog || dialog.contains(target.box.current)));
  // A field's own box first: a pane's terminal and its composer share one card.
  const holding = (node: Node | null) =>
    open.find(({box}) => box.current!.contains(node)) ?? open.find(({box}) => (box.current!.closest('[data-card], [data-split], [data-give-task]') ?? box.current!).contains(node));
  const hit = (dialog && open[0]) || holding(under) || holding(document.activeElement);
  if (hit) return hit.add(files);
  if (dialog) return;
  openStartNew();
  attachFiles(NEW_TASK, files);
}

/** A file dragged over any part of the page: one overlay over all of it, and the drop goes to a field. */
export function PageDrop() {
  const [isOver, setOver] = useState(false);
  const layer = useRef<HTMLDivElement>(null);
  useEffect(() => {
    // A dragged selection of text is not a file.
    const hasFiles = (event: DragEvent) => !!event.dataTransfer?.types.includes('Files');
    const over = (event: DragEvent) => {
      if (!hasFiles(event)) return;
      // Else the browser opens the file in place of the board.
      event.preventDefault();
      event.dataTransfer!.dropEffect = 'copy';
      setOver(true);
    };
    // Out of the window: there is nothing it went to.
    const leave = (event: DragEvent) => event.relatedTarget === null && setOver(false);
    const dropped = (event: DragEvent) => {
      setOver(false);
      if (!hasFiles(event)) return;
      event.preventDefault();
      drop(event.target as Node, [...event.dataTransfer!.files]);
    };
    const end = () => setOver(false);
    const all = [['dragenter', over], ['dragover', over], ['dragleave', leave], ['drop', dropped], ['dragend', end]] as const;
    all.forEach(([name, on]) => window.addEventListener(name, on));
    return () => all.forEach(([name, on]) => window.removeEventListener(name, on));
  }, []);
  // In the top layer, so it is over an open window too.
  useEffect(() => {
    if (isOver) layer.current?.showPopover();
  }, [isOver]);
  if (!isOver) return null;
  return (
    <div ref={layer} popover="manual" data-drop-overlay="" style={{position: 'fixed', inset: 0, width: '100%', height: '100%', margin: 0, padding: 0, border: 0, background: 'rgba(0, 0, 0, 0.8)', pointerEvents: 'none'}}>
      <Overlay
        isOpen
        align="center"
        content={
          <VStack gap={2} hAlign="center" padding={4}>
            <Icon icon={Paperclip} size="lg" color="inherit" />
            <Heading level={2} color="inherit" justify="center">
              Add anything
            </Heading>
            <Text color="inherit" justify="center">
              Drop any file here to add it to the conversation
            </Text>
          </VStack>
        }>
        <div style={{width: '100vw', height: '100dvh'}} />
      </Overlay>
    </div>
  );
}

/**
 * Whether the choices stand beside `+`: their one line fits between it and Send. Measured, as a
 * flex row cannot put what does not fit above the box it is in.
 */
function useBeside(box: RefObject<HTMLElement | null>, isAsked: boolean) {
  const [isBeside, setBeside] = useState(false);
  useLayoutEffect(() => {
    const [plus, send, choices] = ['[data-plus]', '[data-send]', '[data-choices]'].map(part => box.current?.parentElement?.querySelector<HTMLElement>(part));
    if (!isAsked || !plus || !send || !choices) return void setBeside(false);
    const look = () => {
      let row: HTMLElement = plus;
      while (!row.contains(send)) row = row.parentElement!;
      // Not laid out, so there is nothing to measure.
      if (!row.clientWidth) return;
      const was = choices.style.cssText;
      Object.assign(choices.style, {width: 'max-content', flexWrap: 'nowrap'});
      const needed = choices.offsetWidth;
      choices.style.cssText = was;
      // The footer's own gap, and the one after `+`.
      setBeside(needed <= row.clientWidth - plus.offsetWidth - send.offsetWidth - 16);
    };
    look();
    const watch = new ResizeObserver(look);
    for (const part of [box.current!, choices]) watch.observe(part);
    return () => watch.disconnect();
  }, [box, isAsked, isBeside]);
  return isBeside;
}

type Props = Omit<ComponentProps<typeof ChatComposer>, 'onSubmit' | 'input' | 'headerActions' | 'footerActions' | 'sendButton' | 'onChange' | 'value'> & {
  /** The card whose draft and files these are. */
  field: string;
  text: ComponentProps<'textarea'> & {'data-autofocus'?: true};
  onSend: () => void;
  isSendOff?: boolean;
  sendLabel?: string;
  /** The send button is elsewhere: a phone's window has it on its title row, above the keyboard (#1659). */
  hasNoSend?: boolean;
  /** A question's options: small buttons beside Send where one line holds them, else above the box. */
  choices?: ReactNode;
  /** The choices do not go beside Send, however short: one has a detail line. */
  isChoicesAbove?: boolean;
  /** The box stays in sight above a phone's keyboard (`seen.ts`). */
  isKeptSeen?: boolean;
};

export function Composer({field, text, onSend, isSendOff, hasNoSend, sendLabel = 'Send', choices, isChoicesAbove, isKeptSeen, ...rest}: Props) {
  const {draft = '', files = []} = useKept().cards[field] ?? {};
  const box = useRef<HTMLDivElement>(null);
  const add = (some: File[]) => attachFiles(field, some);
  useDropTarget(box, add);
  useFailedFiles(files, file => detachFile(field, file.key));
  const shown = files.filter(file => file.phase !== 'failed');
  const isBeside = useBeside(box, !!choices && !isChoicesAbove);
  const group = choices && (
    <div data-choices="" style={{display: 'flex', flexWrap: 'wrap', alignItems: 'stretch', gap: 'var(--spacing-2)', minWidth: 0, ...(isBeside && {marginInlineStart: 'var(--spacing-1)'})}}>
      {choices}
    </div>
  );
  const composer = (
    <div
      ref={box}
      data-keep-seen={isKeptSeen ? '' : undefined}
      style={{minWidth: 0, width: '100%', ...ROUND, ...QUIET_RING}}
      onPaste={event => {
        // Pasted text stays text.
        const some = [...event.clipboardData.files];
        if (!some.length) return;
        event.preventDefault();
        add(some);
      }}>
      <ChatComposer
        {...rest}
        style={FRAME}
        onSubmit={onSend}
        // In the input's own place, above the text: the library's header row grows with what is in
        // it and so cannot scroll, and its drawer is a panel behind the box.
        input={
          <VStack gap={2} style={{minWidth: 0}}>
            {shown.length > 0 && (
              <Ringed>
                <Tiles files={shown} onRemove={file => detachFile(field, file.key)} />
              </Ringed>
            )}
            <textarea value={draft} style={FIELD} {...text} />
          </VStack>
        }
        footerActions={
          <Ringed>
            <div data-plus="" style={{display: 'flex', flexShrink: 0}}>
              <PlusMenu add={add} />
            </div>
            {isBeside && group}
          </Ringed>
        }
        // The library names its button itself; its own name is taken by the note's.
        sendButton={
          <Ringed>
            <div data-send="" style={{display: 'flex'}}>
              {!hasNoSend && <ChatSendButton {...({label: sendLabel} as object)} isDisabled={!!isSendOff || !composed(draft, files) || isUploading(files)} onSend={onSend} style={ROUND_SEND} />}
            </div>
          </Ringed>
        }
      />
    </div>
  );
  if (!choices) return composer;
  return (
    <VStack gap={2} style={{minWidth: 0, width: '100%'}}>
      {!isBeside && group}
      {composer}
    </VStack>
  );
}
