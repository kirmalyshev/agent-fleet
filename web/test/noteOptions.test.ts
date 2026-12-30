import {strict as assert} from 'node:assert';
import {test} from 'node:test';
import {needsNote} from '../src/inbox.ts';
import cases from './noteOptions.json';

// The hub reads the same words (`wants_note` in src/state/merge_card.rs) and is tested on this list too.
test('the options that open the note field, as the hub knows them (#2898)', () => {
  for (const option of cases.wantsNote) assert.ok(needsNote(option), `needs a note: ${option}`);
  for (const option of cases.plain) assert.ok(!needsNote(option), `a plain pick: ${option}`);
});
