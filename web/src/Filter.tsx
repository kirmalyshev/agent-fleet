// A tab's filter, with the key that goes to it.
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {TextInput} from '@astryxdesign/core/TextInput';
import {Search} from 'lucide-react';
import {Caps, Quiet} from './KeyHint.tsx';
import {keyFor} from './keys.ts';

/** How `/` finds the field. */
export const FILTER = '[data-filter] input';

export function Filter({value, onChange, width = 220}: {value: string; onChange: (value: string) => void; width?: number | string}) {
  const {isMobile} = useAppShellMobile();
  return (
    <div data-filter="" style={{position: 'relative', width}}>
      <TextInput label="Filter" isLabelHidden placeholder="Filter" startIcon={Search} hasClear width="100%" value={value} onChange={onChange} />
      {/* Where the clear button comes once something is typed. Ours: the library's field has no slot at its end. */}
      {!isMobile && !value && (
        <span aria-hidden="true" style={{position: 'absolute', insetInlineEnd: 6, top: 0, bottom: 0, display: 'flex', alignItems: 'center', pointerEvents: 'none'}}>
          <Quiet>
            <Caps keys={keyFor('filter')!.press[0]} />
          </Quiet>
        </span>
      )}
    </div>
  );
}
