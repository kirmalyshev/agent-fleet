import assert from 'node:assert/strict';
import {test} from 'node:test';
import {currentIndex, deurl, inboxItems, inboxOrder, linkify, needsNote, optParts, paragraphs, pickNext, recommendedIndex, refLabel, settling, webUrl, type Item} from '../src/inbox.ts';

test('an option that asks for a note needs one', () => {
  for (const option of [
    'Нужны правки — напишите их в заметке',
    'Ни одна — напишите в заметке, что изменить',
    'Напишу свою — впишите её в заметку',
    'Other…',
    'Changes needed — say which',
    'Нужны изменения',
    'Changes requested',
    'Request changes',
    'Не так, переделать',
    'Другое',
    'Other',
    'Другой вариант',
    'Edit first',
    'Changes',
    'Да, но с поправками',
  ]) assert.ok(needsNote(option), `needs a note: ${option}`);
  assert.ok(needsNote('Yes', {note_options: ['Yes']}), "the asker's note_options name one exactly");
  assert.ok(!needsNote('Yes', {note_options: ['No']}), 'and only those');
});

test('a plain pick needs none', () => {
  for (const option of [
    'Да, делаем так — начинаем сборку',
    'Оставить — ничего не менять',
    'Нет, пропустить — отметить как непроверенное',
    'Пока никому — держим выключенным',
    'Сайт €9.99, США $9.99 — поднять сейчас',
    'Deploy — canary first',
    'Да, отправка сейчас',
    'Справка — оставить',
    'Publish the release notes',
    'Без комментариев — закрыть',
    'Оставить без изменений',
    'Не нравится само яблоко — другой фрукт',
    'No other changes — ship',
  ]) assert.ok(!needsNote(option), `a plain pick: ${option}`);
});

test('the recommendation marks its option by label, text or place', () => {
  const options = ['Yes — ship it', 'No — wait'];
  assert.deepEqual(['No', 'Yes — ship it', '2', '3', '0', 'Maybe', null].map(r => recommendedIndex(options, r)), [1, 0, 1, -1, -1, -1, -1]);
});

test('the current answer marks the longest option it came from', () => {
  assert.equal(currentIndex(['Deploy', 'Deploy — canary'], 'Deploy — canary — tonight'), 1);
  assert.equal(currentIndex(['Deploy'], 'Deployment'), -1);
});

const item = (id: string, since: string, extra: Partial<Item> & {notUrgent?: boolean} = {}): Item => ({
  ...extra,
  id,
  ask: {by: 'agent:h/s/lead', question: id, since, not_urgent: extra.notUrgent},
});

test('what blocks work comes first, then the oldest; not urgent apart', () => {
  const {now, later} = inboxOrder([
    item('old', '2026-01-01T00:00:00Z'),
    item('new-blocks', '2026-01-03T00:00:00Z', {blocks: true}),
    item('mid', '2026-01-02T00:00:00Z'),
    item('later', '2026-01-01T00:00:00Z', {notUrgent: true}),
  ]);
  assert.deepEqual(now.map(i => i.id), ['new-blocks', 'old', 'mid']);
  assert.deepEqual(later.map(i => i.id), ['later']);
});

test('the filter matches asker, question and task; an answered card leaves 5 s on and acked, not before', () => {
  const now = Date.parse('2026-01-01T12:00:00Z');
  const answered = (id: string, acked: string | null, at: string, extra: Partial<Item> = {}) =>
    item(id, '2026-01-01T00:00:00Z', {answer: {answer: 'y', acked, at}, ...extra});
  const taken = '2026-01-01T11:59:59Z';
  const all = [
    item('Cart', '2026-01-01T00:00:00Z'),
    answered('over', taken, '2026-01-01T11:59:55Z'),
    answered('young', taken, '2026-01-01T11:59:58Z'),
    answered('unread', null, '2026-01-01T11:00:00Z'),
    answered('changing', taken, '2026-01-01T11:00:00Z', {pending: {answer: 'n', approve: false, held: 'h', until: taken}}),
  ];
  assert.deepEqual(inboxItems(all, '', now).sent.map(i => i.id), ['young', 'unread', 'changing']);
  assert.deepEqual(inboxItems(all, '', now, id => id === 'over').sent.map(i => i.id), ['over', 'young', 'unread', 'changing']);
  assert.deepEqual(inboxItems(all, ' cart ', now).live.map(i => i.id), ['Cart']);
  assert.equal(inboxItems(all, 'nothing', now).live.length, 0);
});

test('the focus goes to the next open card below, else the first above', () => {
  const c = (id: string, open: boolean) => ({id, open});
  assert.equal(pickNext([c('a', false), c('b', true), c('c', true)], 'a'), 'b');
  assert.equal(pickNext([c('a', true), c('b', false), c('c', false)], 'c'), 'a');
  assert.equal(pickNext([c('a', false), c('b', false)], 'b'), null);
  assert.equal(pickNext([c('a', false), c('b', false), c('c', true)], 'a'), 'c');
});

test('no answer right after the focus moved on, nor from a held key', () => {
  assert.ok(settling(1000, 900, false));
  assert.ok(!settling(1600, 900, false));
  assert.ok(settling(5000, 0, true));
});

test('only http(s) becomes a link, and a labelled line reads as one', () => {
  assert.deepEqual(linkify('see https://example.com/a(b). now'), [{text: 'see '}, {text: 'https://example.com/a(b)', url: 'https://example.com/a(b)'}, {text: '. now'}]);
  assert.deepEqual(linkify('Preview: https://example.com/x'), [{text: 'Open preview', url: 'https://example.com/x'}]);
  assert.deepEqual(linkify('javascript:alert(1) data:text/html,x'), [{text: 'javascript:alert(1) data:text/html,x'}]);
  assert.ok(!webUrl('javascript:alert(1)') && !webUrl('data:x') && webUrl('HTTPS://example.com'));
});

test('an option splits into label and detail, its addresses out of the text', () => {
  assert.deepEqual(optParts('Yes — ship it'), {label: 'Yes', detail: 'ship it'});
  assert.equal(deurl('Ship (https://example.com/pr/1)'), 'Ship');
  assert.equal(deurl('https://example.com/x'), 'https://example.com/x');
});

test('context keeps its paragraphs and lines', () => {
  assert.deepEqual(paragraphs('one\ntwo\n\nthree\n  \n'), [['one', 'two'], ['three']]);
});

test('a pull request reads as owner/repo#n', () => {
  assert.equal(refLabel('https://github.com/acme/site/pull/88'), 'acme/site#88');
  assert.equal(refLabel('https://example.com/x'), 'example.com');
});
