// What types into a pane on an Android touch screen (#1853): an ordinary text field. Android's
// keyboards lose characters in xterm's own hidden one.
import type {Ref} from 'react';
import {FIELD} from './Attach.tsx';
import {FIELD_MARK, edited, pasted, typed, type Input} from './panes.ts';

/** Forgets what the field holds, so that a later Backspace takes nothing typed some other way. */
export const emptied = (field: HTMLInputElement) => {
  field.dataset.held = FIELD_MARK;
  // With the mark in it the field is not empty, and would not show what it is for.
  field.value = field === document.activeElement ? FIELD_MARK : '';
};

type Props = {
  ref: Ref<HTMLInputElement>;
  /** `false`: nothing was sent. */
  send: (input: Input) => boolean;
};

// Our own input: it keeps what it holds itself, and the library's text field is controlled.
export function PaneField({ref, send}: Props) {
  return (
    <input
      ref={ref}
      data-pane-field=""
      aria-label="Type into the pane"
      placeholder="Type into the terminal"
      autoCapitalize="off"
      autoCorrect="off"
      autoComplete="off"
      spellCheck={false}
      enterKeyHint="send"
      style={{...FIELD, minHeight: 44, paddingInline: 8, border: '1px solid var(--color-border)', borderRadius: 'var(--radius-element)'}}
      onFocus={event => void (event.currentTarget.value ||= FIELD_MARK)}
      onBlur={event => {
        if (event.currentTarget.value === FIELD_MARK) event.currentTarget.value = '';
      }}
      onInput={event => {
        const field = event.currentTarget;
        const held = field.dataset.held ?? FIELD_MARK;
        const data = edited(held, field.value);
        // Not sent: the field goes back, so that nothing seen in it is missing from the pane.
        if (data && !send(typed(data))) return void (field.value = held);
        if (!field.value) field.value = FIELD_MARK;
        field.dataset.held = field.value;
      }}
      onKeyDown={event => {
        // Also while a word is still composed: its letters went as they came, and a keyboard's own
        // Enter does not end the composition first.
        if (event.key !== 'Enter') return;
        event.preventDefault();
        if (send(typed('\r'))) emptied(event.currentTarget);
      }}
      onPaste={event => {
        event.preventDefault();
        const text = event.clipboardData.getData('text/plain');
        if (text && send(pasted(text))) emptied(event.currentTarget);
      }}
    />
  );
}
