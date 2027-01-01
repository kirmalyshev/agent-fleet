import assert from 'node:assert/strict';
import {test} from 'node:test';
import {breakLists, currentIndex, deurl, headingOf, inboxItems, isShort, layout, inboxOrder, listItem, linkify, linksIn, namesManyRepos, needsNote, oldTrees, optParts, paragraphs, pickNext, recommendedIndex, refLabel, settling, isSentBack, shortText, shortUrl, webUrl, whyYou, revealed, splitCommands, type Item} from '../src/inbox.ts';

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
  assert.deepEqual(linkify('see https://example.com/a(b). now'), [{text: 'see '}, {text: 'example.com/a(b)', url: 'https://example.com/a(b)'}, {text: '. now'}]);
  assert.deepEqual(linkify('Preview: https://example.com/x'), [{text: 'Preview', url: 'https://example.com/x'}]);
  // The asker's label as written: none reads "Open" twice (#3277).
  assert.deepEqual(linkify('Открыть макет: https://example.com/x'), [{text: 'Открыть макет', url: 'https://example.com/x'}]);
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

test('a short question is its own heading; a long one takes its task title, else an id', () => {
  const tasks = {'task:p/1': {title: 'Pick a plan'}};
  const long = `${'The facts of the matter. '.repeat(10)}Ship it?`;
  assert.ok(isShort('Ship it? The canary is green.'));
  for (const not of ['One. Two. Ship it?', 'x'.repeat(161), 'Ship it?\nNow?']) assert.ok(!isShort(not), not);
  assert.equal(headingOf('A1', {question: 'Ship it?', task: 'task:p/1'}, tasks), 'Ship it?');
  assert.equal(headingOf('A1', {question: long, task: 'task:p/1'}, tasks), 'Pick a plan');
  assert.equal(headingOf('A1', {question: long, task: 'task:p/2'}, tasks), 'p/2');
  assert.equal(headingOf('A1', {question: long}, tasks), 'A1');
});

test('a list written in one line gets a line for each item and for Options:', () => {
  assert.equal(breakLists('Two ways: (1) keep it (2) drop it. Options: A) keep B) drop'), 'Two ways:\n(1) keep it\n(2) drop it.\nOptions:\nA) keep\nB) drop');
  assert.equal(breakLists('Варианты: А) да Б) нет'), 'Варианты:\nА) да\nБ) нет');
  assert.equal(breakLists('A) yes (see A) B) no'), 'A) yes (see A)\nB) no');
  assert.equal(breakLists('Already:\n(1) one\n(2) two'), 'Already:\n(1) one\n(2) two');
});

test('a mark that is no list stays in its line', () => {
  for (const text of [
    'Call f(1) then f(2) on it',
    'Keep it (see A) or move it (see B) later',
    'Only step (1) is done',
    'Both (1) and (2) are fine',
    'Both (1), (2) look alike',
    'The plan B) is odd',
  ]) assert.equal(breakLists(text), text);
});

test('the last sentence that asks stands apart', () => {
  assert.deepEqual(layout('The build is red. The fix is small, e.g. One line. Implement B?'), {body: [['The build is red. The fix is small, e.g. One line.']], asks: 'Implement B?'});
  assert.deepEqual(layout('First.\n\nSecond line\nShip it?'), {body: [['First.'], ['Second line']], asks: 'Ship it?'});
  assert.equal(layout('Nothing is asked here. It only tells.').asks, null);
  assert.equal(layout('One very long question with no sentence before it?').asks, null);
  assert.equal(layout('Which one: A) this one B) or that one?').asks, null);
});

test("a gone asker's question goes last unless it blocks work", () => {
  const item = (id: string, more: Partial<Item> = {}): Item => ({id, ask: {by: 'a', question: 'q', since: '2026-01-01T00:00:00Z'}, ...more});
  const {now, later, gone} = inboxOrder([item('up'), item('gone', {gone: {to: 'x'}}), item('stuck', {gone: {}, blocks: true})]);
  assert.deepEqual([now.map(i => i.id), later, gone.map(i => i.id)], [['stuck', 'up'], [], ['gone']]);
});

test('a list gets a gap before it, and the advice after its last item one of its own', () => {
  assert.deepEqual(layout('Two ways. Options: A) keep B) drop. I recommend B: it is small. Implement B?'), {
    body: [['Two ways.'], ['Options:', 'A) keep', 'B) drop.'], ['I recommend B: it is small.']],
    asks: 'Implement B?',
  });
  assert.deepEqual(listItem('(2) drop it'), {mark: '(2)', text: 'drop it'});
  assert.equal(listItem('Options:'), null);
});

test('an address reads short; a repository is named when a card names more than one (#1498)', () => {
  const pull = 'https://github.com/acme/site/pull/88';
  assert.equal(shortUrl(pull), '#88');
  assert.equal(shortUrl(`${pull}/files#diff-1`, true), 'acme/site#88');
  assert.equal(shortUrl('https://example.com/docs/setup/?q=1'), 'example.com/docs/setup');
  assert.equal(shortUrl('https://example.com/acme/site/actions/runs/123456789/job/42'), 'example.com/…/42');
  assert.equal(shortUrl(`https://example.com/${'a'.repeat(60)}`), `example.com/${'a'.repeat(23)}…`);
  // Only GitHub's own address is a number: another host, or one hidden behind a user name, shows.
  assert.equal(shortUrl('https://git.example.com/acme/site/pull/8'), 'git.example.com/acme/site/pull/8');
  assert.equal(shortUrl('https://github.com@example.com/a/b/pull/8'), 'example.com/a/b/pull/8');
  assert.equal(shortUrl('https://['), 'https://[');
  assert.equal(shortText(`Ship ${pull}, or wait?`), 'Ship #88, or wait?');

  assert.ok(!namesManyRepos([pull, 'and Acme/Site#90', null, 'docs/GUIDE.md and https://example.com/a/b#3']));
  assert.ok(namesManyRepos([pull, 'see acme/api#3']));
  assert.ok(namesManyRepos([`(${pull}).`, 'https://github.com/acme/api/issues/3']));
});

test('owner/repo#n becomes a link; a path or an anchor does not (#1498)', () => {
  assert.deepEqual(linkify('- (acme/site#101): done'), [
    {text: '- ('},
    {text: 'acme/site#101', url: 'https://github.com/acme/site/issues/101'},
    {text: '): done'},
  ]);
  for (const not of ['src/a/b#1', './a/b#1', 'a/b#1x', 'task:a/1', '#12']) assert.deepEqual(linkify(not), [{text: not}], not);
  assert.deepEqual(linksIn('a/b#1 and https://example.com/x\na/b#1').map(l => l.text), ['a/b#1', 'example.com/x']);
});

test('a dash list keeps its items; no advice is split out of one (#1498)', () => {
  assert.deepEqual(listItem('- ship it'), {mark: '-', text: 'ship it'});
  assert.equal(listItem('-5 degrees'), null);
  const text = 'Two are ready:\n- one\n- two. I recommend both.\n- Ship them?';
  assert.deepEqual(layout(text), {body: [text.split('\n')], asks: null});
});

test('an address the cut leaves unreadable stays as text and breaks nothing (#1498)', () => {
  for (const text of ['http://[::1]', 'see https://[fe80::1].', 'https://[']) {
    assert.ok(!namesManyRepos([text]), text);
    assert.doesNotThrow(() => [linkify(text), shortText(text), linksIn(text)], text);
  }
});

test('the `$ ` lines of a context are its commands, and what a reader cannot see is written out (#1641)', () => {
  assert.deepEqual(splitCommands("Facts.\n\n$ laptop: git commit -m 'a: b'\r\n$ echo a: b\n$5 a seat\n $ ls\n$ "), {
    words: 'Facts.\n\n$5 a seat\n $ ls\n$ ',
    commands: [{machine: 'laptop', command: "git commit -m 'a: b'"}, {machine: undefined, command: 'echo a: b'}],
  });
  assert.equal(revealed('ls -a é я'), 'ls -a é я');
  // The characters `ask` refuses (`is_hidden_char` in `src/state/asks.rs`).
  for (const hidden of ['\t', '\r', '\u001b', '\u00a0', '\u200b', '\u202e', '\u2028', '\u2066', '\u2800', '\ufe0f', '\ufeff', '\u{e0041}']) {
    assert.match(revealed(`a${hidden}b`), /^a⟨U\+[0-9A-F]{4,}⟩b$/, hidden.codePointAt(0)!.toString(16));
  }
  assert.equal(shortText('see `curl https://example.com/a/b`'), 'see `curl https://example.com/a/b`');
});

test('the footnote names the rule and why, and is not drawn with neither (#1741)', () => {
  const ask = {by: 'agent:h/s/a', question: 'q', since: ''};
  assert.equal(whyYou(ask), null);
  assert.equal(whyYou({...ask, rule: ' ', why: null}), null);
  assert.deepEqual(whyYou({...ask, rule: 'money', why: 'It costs money.'}), {rule: 'money', why: 'It costs money.'});
  assert.deepEqual(whyYou({...ask, why: 'It costs money.'}), {rule: undefined, why: 'It costs money.'});
});

test('the PR form of a forge that numbers apart is text, not a link', () => {
  assert.deepEqual(linkify('see team/app#pr2 and #pr2'), [{text: 'see team/app#pr2 and #pr2'}]);
});

test('a card sent back and a question it passed on are both read as sent back (#2881)', () => {
  assert.ok(isSentBack({answer: 'Decide this yourself — keep it cheap', avoidable: true}));
  assert.ok(isSentBack({answer: 'Sent back: lead decides', avoidable: true}));
  assert.ok(!isSentBack({answer: 'Sent back: by courier', avoidable: null}));
  assert.ok(!isSentBack({answer: 'Yearly first', avoidable: true}), 'an old page’s tick is no send back');
});

test('own words on the card about the old worktrees leave it there to change, an option does not', () => {
  const ask = {by: 'host:studio', question: 'q', options: ['Keep', 'Delete — these 2 only'], cause: 'ownerless@studio/before-fleet', context: 'w\n\n- a: /a\n- b: /b', since: '2026-01-01T00:00:00Z'};
  const shown = (answer: string) => inboxItems([{id: 'c', ask, answer: {answer, acked: '2026-01-01T00:01:00Z', at: '2026-01-01T00:01:00Z'}}], '', Date.parse('2026-01-01T09:00:00Z')).sent.length;
  assert.deepEqual(['Delete', 'Delete — these 2 only — not a', 'Keep', 'Delete — these 2 only'].map(shown), [1, 1, 0, 0]);
});

test('the card about the worktrees from before the fleet reads as its names and paths, any other text as it is', () => {
  const cause = 'ownerless@studio/before-fleet';
  const context = 'Their commits are pushed.\n\n- login (shop): /w/shop: old/login\n- cart: /w/cart';
  assert.deepEqual(oldTrees({cause, context}), {
    words: 'Their commits are pushed.',
    trees: [{name: 'login (shop)', path: '/w/shop: old/login'}, {name: 'cart', path: '/w/cart'}],
  });
  // The words of a project's own cleanup script stand on the first line (#2968).
  const words = "Their commits are pushed. Files git ignores, such as .env, go too. shop's own cleanup script runs too and may remove more, such as the branch.";
  assert.deepEqual(oldTrees({cause, context: `${words}\n\n- cart: /w/cart`}), {words, trees: [{name: 'cart', path: '/w/cart'}]});
  // The card of a project connected later names it in between.
  assert.equal(oldTrees({cause: 'ownerless@studio/acme/shop/before-fleet', context})?.trees.length, 2);
  assert.equal(oldTrees({cause: 'ownerless@studio', context}), null);
  assert.equal(oldTrees({context}), null);
  for (const other of [null, 'Words alone.', `${context}\nand one line more`]) assert.equal(oldTrees({cause, context: other}), null);
});
