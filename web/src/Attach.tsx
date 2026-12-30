// The one part every field that writes to an agent has (#1713): the UI library's chat composer. One box with the files on top, the text, then `+` and the send button; paste,
// and a drop anywhere on the page. The terminal, which has no text box, takes the menu and the tiles.
import {useEffect, useRef, useState, type ComponentProps, type CSSProperties, type ReactNode, type RefObject} from 'react';
import {ChatComposer, ChatSendButton} from '@astryxdesign/core/Chat';
import {Card} from '@astryxdesign/core/Card';
import {DropdownMenu} from '@astryxdesign/core/DropdownMenu';
import {Icon} from '@astryxdesign/core/Icon';
import {IconButton} from '@astryxdesign/core/IconButton';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Spinner} from '@astryxdesign/core/Spinner';
import {Heading, Text} from '@astryxdesign/core/Text';
import {Thumbnail} from '@astryxdesign/core/Thumbnail';
import {useToast} from '@astryxdesign/core/Toast';
import {FileText, Paperclip, Plus, X} from 'lucide-react';
import {composed, isUploading, parsed, type Attached, type SentFile} from './attach.ts';
import {Picture} from './Late.tsx';
import {NEW_TASK, attachFiles, detachFile, useKept} from './inboxStore.ts';
import {openStartNew} from './opener.ts';
import {TOKEN, load} from './storage.ts';
import {pictureOf} from './upload.ts';

/**
 * A bare field: the composer's box around it is what is seen. It grows with the text. Our own
 * textarea, as the library's input is contentEditable and changes typing, paste and history.
 */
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
      {/* The picker alone: the library's file field is a visible one, and this opens from a menu. */}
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

/** How far the x's box stands out of its tile, up and to the end, to a finger (#2090). */
const reach = () => (matchMedia('(pointer: coarse)').matches ? 16 : 0);

/**
 * The x in a tile's upper corner. To a finger its box is 44 px and reaches out over that corner, so
 * a tap in the middle of the picture opens it. Our own: no theme key makes a thumbnail's x so large.
 */
function CornerRemove({name, onRemove}: {name: string; onRemove: () => void}) {
  const out = reach();
  const size = out ? 44 : 28;
  return (
    <IconButton
      label={`Remove ${name}`}
      size="sm"
      variant="ghost"
      icon={
        <span style={{position: 'absolute', top: out, insetInlineEnd: out, display: 'grid', placeItems: 'center', width: 20, height: 20, background: 'var(--color-background-inverted)', color: 'var(--color-background-card)', boxShadow: '0 0 0 1px var(--color-background-card)'}}>
          <Icon icon={X} size="xsm" color="inherit" />
        </span>
      }
      onClick={onRemove}
      style={{position: 'absolute', top: -out, insetInlineEnd: -out, width: size, height: size, padding: 0, background: 'transparent'}}
    />
  );
}

const KINDS: Record<string, string> = {md: 'Markdown', markdown: 'Markdown', json: 'JSON', csv: 'CSV', log: 'Log', yaml: 'YAML', yml: 'YAML'};
/** What a text file is, by its given name. */
const kindOf = (name: string) => KINDS[name.slice(name.lastIndexOf('.') + 1).toLowerCase()] ?? 'Text';

/**
 * A file that is not a picture: its icon, name and kind, and the x where it can still be taken out.
 * Our own card: the library's file tag has no kind and no tile.
 */
function FileTile({name, isLoading, onRemove}: {name: string; isLoading?: boolean; onRemove?: () => void}) {
  return (
    <div style={{position: 'relative'}}>
      <Card padding={2} maxWidth={260} height={64} style={{border: '1px solid var(--color-border)', boxSizing: 'border-box'}}>
        <HStack gap={2} vAlign="center" style={{height: '100%', ...(onRemove && {paddingInlineEnd: 28})}}>
          <div style={{display: 'grid', placeItems: 'center', flexShrink: 0, width: 40, height: 40, borderRadius: 'var(--radius-inner)', background: 'var(--color-background-blue)', color: 'var(--color-icon-blue)'}}>
            {isLoading ? <Spinner size="sm" aria-label={`Uploading ${name}`} /> : <Icon icon={FileText} color="inherit" />}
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
      {isOpen && src && <Picture isOpen onOpenChange={setOpen} media={{src, alt: name}} />}
    </div>
  );
}

// One line that scrolls sideways; the padding leaves room for a focus ring, and where an x stands
// out of its tile, for that: the line clips, and the next tile keeps its own area.
function Row({children, out = 0}: {children: ReactNode; out?: number}) {
  return (
    <HStack gap={out ? 4 : 2} wrap="nowrap" vAlign="start" role="list" aria-label="Attached files" style={{overflowX: 'auto', padding: 2, ...(out && {paddingTop: out, paddingInlineEnd: out})}}>
      {children}
    </HStack>
  );
}

const Item = ({phase, children}: {phase?: string; children: ReactNode}) => (
  <div role="listitem" data-attached={phase} style={{flexShrink: 0}}>
    {children}
  </div>
);

/** The files of a field that has not been sent. */
export function Tiles({files, onRemove}: {files: Attached[]; onRemove: (file: Attached) => void}) {
  return (
    <Row out={reach()}>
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
    <div ref={layer} popover="manual" data-drop-overlay="" style={{position: 'fixed', inset: 0, display: 'grid', placeItems: 'center', width: '100%', height: '100%', margin: 0, padding: 0, border: 0, background: 'var(--color-overlay)', pointerEvents: 'none'}}>
      {/* On a panel of its own: the page behind a light scrim would run through the words. */}
      <VStack gap={2} hAlign="center" padding={4} style={{margin: 16, background: 'var(--color-background-popover)', color: 'var(--color-text-primary)', border: 'var(--border-width) solid var(--color-border-emphasized)'}}>
        <Icon icon={Paperclip} size="lg" color="inherit" />
        <Heading level={2} color="inherit" justify="center">
          Add anything
        </Heading>
        <Text color="inherit" justify="center">
          Drop any file here to add it to the conversation
        </Text>
      </VStack>
    </div>
  );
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
  /** Text only: no attach button, and a file dropped or pasted stays out (#2500). */
  hasNoFiles?: boolean;
  /** The field of a question the Inbox does not list: its files are kept as `beside` (#3001). */
  isBeside?: true;
};

export function Composer({field, text, onSend, isSendOff, hasNoSend, sendLabel = 'Send', hasNoFiles, isBeside, ...rest}: Props) {
  const {draft = '', files = []} = useKept().cards[field] ?? {};
  const box = useRef<HTMLDivElement>(null);
  const noBox = useRef<HTMLDivElement>(null);
  const add = (some: File[]) => attachFiles(field, some, isBeside && {beside: true});
  useDropTarget(hasNoFiles ? noBox : box, add);
  useFailedFiles(files, file => detachFile(field, file.key));
  const shown = hasNoFiles ? [] : files.filter(file => file.phase !== 'failed');
  return (
    <div
      ref={box}
      style={{minWidth: 0, width: '100%'}}
      onPaste={event => {
        // Pasted text stays text.
        const some = [...event.clipboardData.files];
        if (!some.length || hasNoFiles) return;
        event.preventDefault();
        add(some);
      }}>
      <ChatComposer
        {...rest}
        onSubmit={onSend}
        // In the input's own place, above the text: the library's header row grows with what is in
        // it and so cannot scroll, and its drawer is a panel behind the box.
        input={
          <VStack gap={2} style={{minWidth: 0}}>
            {shown.length > 0 && (
              <Tiles files={shown} onRemove={file => detachFile(field, file.key)} />
            )}
            {/* Ours, not the library's editable box: paste, drafts and keys work on a text area. */}
            <textarea value={draft} style={FIELD} {...text} />
          </VStack>
        }
        footerActions={!hasNoFiles && <PlusMenu add={add} />}
        // The library names its button itself; its own name is taken by the note's.
        sendButton={<>{!hasNoSend && <ChatSendButton {...({label: sendLabel} as object)} isDisabled={!!isSendOff || !composed(draft, hasNoFiles ? [] : files) || (!hasNoFiles && isUploading(files))} onSend={onSend} />}</>}
      />
    </div>
  );
}
