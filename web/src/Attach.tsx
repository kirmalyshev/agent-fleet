// The one part every field that writes to an agent has (#1713): paste, drop and pick, and a chip
// for each file. A field wraps itself in `Attaching`; the terminal, which has no text to hold a
// file's place, uses the chips and the button alone.
import {useRef, type ClipboardEvent, type DragEvent, type ReactNode} from 'react';
import {Button} from '@astryxdesign/core/Button';
import {Icon} from '@astryxdesign/core/Icon';
import {IconButton} from '@astryxdesign/core/IconButton';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import {Thumbnail} from '@astryxdesign/core/Thumbnail';
import {Token} from '@astryxdesign/core/Token';
import {FileText, Paperclip} from 'lucide-react';
import {heldIn, sizeSaid, waits, type Attached} from './attach.ts';
import {attachFiles, detachFile, retryFile, useKept} from './inboxStore.ts';
import {pictureOf} from './upload.ts';

/** A dragged selection of text is not a file: only files are taken from the browser. */
const hasFiles = (event: DragEvent) => event.dataTransfer.types.includes('Files');

/**
 * A file let go beside a field would open in the browser instead of the board. Over the rest of the
 * page it is refused; a field's own handlers run first and are left as they are.
 */
export function refuseStrayDrops() {
  for (const kind of ['dragover', 'drop'] as const) {
    window.addEventListener(kind, event => {
      if (event.defaultPrevented || !event.dataTransfer?.types.includes('Files')) return;
      event.preventDefault();
      event.dataTransfer.dropEffect = 'none';
    });
  }
}

/** Paste, drop and drag over, for one box; `add` gets the files. */
export const takesFiles = (add: (files: File[]) => void) => ({
  onPaste: (event: ClipboardEvent) => {
    const files = [...event.clipboardData.files];
    if (!files.length) return;
    event.preventDefault();
    add(files);
  },
  onDragOver: (event: DragEvent) => hasFiles(event) && event.preventDefault(),
  onDrop: (event: DragEvent) => {
    if (!hasFiles(event)) return;
    event.preventDefault();
    add([...event.dataTransfer.files]);
  },
});

/** Opens the files and, on a phone, the photos. */
export function AttachButton({add, isDisabled}: {add: (files: File[]) => void; isDisabled?: boolean}) {
  const input = useRef<HTMLInputElement>(null);
  return (
    <>
      <IconButton label="Attach files" tooltip="Attach files" size="sm" variant="ghost" isDisabled={isDisabled} icon={<Icon icon={Paperclip} size="sm" />} onClick={() => input.current?.click()} />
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

/** Nothing once it is there: the name and size are enough. Why one failed is said below the chips. */
const saidOf = (file: Attached) =>
  file.phase === 'uploading' ? `, uploading ${Math.round(file.part * 100)}%` : file.phase === 'failed' ? ', failed' : '';

export function Chips({files, onRemove, onRetry}: {files: Attached[]; onRemove: (file: Attached) => void; onRetry: (file: Attached) => void}) {
  if (!files.length) return null;
  return (
    <HStack gap={2} wrap="wrap" vAlign="center" role="list" aria-label="Attached files" style={{minWidth: 0}}>
      {files.map(file => {
        const src = pictureOf(file.key);
        const name = `${file.label}, ${sizeSaid(file.size)}`;
        return (
          <HStack key={file.key} gap={1} vAlign="center" role="listitem" data-attached={file.phase} style={{minWidth: 0, maxWidth: '100%'}}>
            {src && <Thumbnail src={src} alt="" label={name} isLoading={file.phase === 'uploading'} />}
            <Token
              label={`${name}${saidOf(file)}`}
              color={file.phase === 'failed' ? 'red' : 'default'}
              icon={src ? undefined : <Icon icon={FileText} size="sm" />}
              onRemove={() => onRemove(file)}
            />
            {file.phase === 'failed' && <Button size="sm" variant="ghost" label="Try again" aria-label={`Try ${file.label} again`} style={{flexShrink: 0}} onClick={() => onRetry(file)} />}
          </HStack>
        );
      })}
    </HStack>
  );
}

/** A field of the card `field` with its files under it. */
export function Attaching({field, children}: {field: string; children: ReactNode}) {
  const {draft = '', files} = useKept().cards[field] ?? {};
  const box = useRef<HTMLDivElement>(null);
  // Where the caret is in the field, so a file's name is put there.
  const add = (some: File[]) => attachFiles(field, some, box.current?.querySelector('textarea') ?? null);
  const why = waits(draft, files);
  return (
    <div ref={box} style={{minWidth: 0, width: '100%'}} {...takesFiles(add)}>
      <VStack gap={1}>
        {children}
        <HStack gap={2} vAlign="center" wrap="wrap">
          <AttachButton add={add} />
          {/* Beside the button while there is room for a chip, else below it. */}
          <div style={{flex: '1 1 200px', minWidth: 0}}>
            <Chips files={heldIn(draft, files)} onRemove={file => detachFile(field, file.key)} onRetry={file => retryFile(field, file.key)} />
          </div>
        </HStack>
        {/* One element, so a screen reader hears it change. */}
        <div aria-live="polite">{why && <Text type="supporting" color="secondary">{why}</Text>}</div>
      </VStack>
    </div>
  );
}
