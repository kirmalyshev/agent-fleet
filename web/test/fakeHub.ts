// A hub for the Inbox's browser tests: it saves a press at once, holds it until its deadline,
// takes it back on Undo, and serves the built page under the hub's own policy (#1269). Invented data.
import {appFile, boardPage} from './appFiles.ts';
import {readFileSync} from 'node:fs';
import {createServer} from 'node:http';
import type {AddressInfo} from 'node:net';
import type {Board} from '../src/board.ts';
import type {Item} from '../src/inbox.ts';
import type {Change} from '../src/delta.ts';
import {changes} from './changes.ts';
import {BOARD} from './fixture.ts';
import {fontAt} from './fontFiles.ts';

const read = (path: string) => readFileSync(new URL(path, import.meta.url), 'utf8');

const ago = (minutes: number) => new Date(Date.now() - minutes * 60_000).toISOString();
export const LEAD = 'agent:studio/acme/pricing-page-and-plan-comparison-lead';
const PICTURE = `<svg xmlns="http://www.w3.org/2000/svg" width="1200" height="750"><rect width="1200" height="750" fill="#dfe3ff"/><rect x="80" y="90" width="480" height="560" fill="#fff"/><rect x="640" y="90" width="480" height="560" fill="#fff"/><text x="120" y="180" font-size="56" font-family="sans-serif">Yearly first</text><text x="680" y="180" font-size="56" font-family="sans-serif">Monthly first</text></svg>`;

export function inbox(): Item[] {
  return [
    {
      id: 'first',
      blocks: true,
      lead: {agent: LEAD, title: 'Pricing page: monthly and yearly plans, compared side by side', url: 'https://github.com/acme/storefront-and-checkout/issues/88', reference: 'acme/storefront-and-checkout#88'},
      ask: {
        by: 'agent:studio/acme/coordinator',
        question: 'Which plan should the pricing page show first?',
        options: ['Yearly first — the saving is shown next to the price', 'Monthly first — keep it as it is today', 'Something else — say what to change'],
        recommendation: 'Yearly first',
        context: 'Both versions are built. Yearly first shows the lower price; monthly first is what visitors see today.\n\nNothing is public until you choose.\nPreview: https://example.com/preview/pricing-page-and-plan-comparison',
        since: ago(158),
      },
    },
    {
      id: 'second',
      lead: {agent: 'agent:mini/acme/storage-and-imports-cleanup-lead-second', title: 'Storage: clean up old imports', url: 'https://github.com/acme/data/issues/31', reference: 'acme/data#31'},
      ask: {
        by: 'agent:mini/acme/coordinator',
        question: 'Delete the 2024 import files?',
        options: ['Yes, delete them — the archive copy stays', 'Keep them — ask again in January'],
        recommendation: '1',
        context: 'They take 48 GB. A copy is in the archive, checked today.',
        since: ago(72),
      },
    },
    {
      id: 'third',
      ask: {
        by: 'agent:mini/acme/release-notes-and-changelog-writer-implementer',
        question: 'Publish the release notes for the new checkout today?',
        options: ['Publish', 'Wait until Monday'],
        since: ago(9),
      },
    },
  ];
}

/** A real hub's state has every map, its task a `blocked_by` and its resource a `waiting`. */
const MAPS = ['agents', 'asks', 'blockers', 'episodes', 'gates', 'hosts', 'limits', 'mail', 'queued', 'quotas', 'replace', 'resources', 'roles', 'tasks', 'worktree_procs', 'worktrees'];
const whole = (state: Board['state']) => ({
  ...Object.fromEntries(MAPS.map(name => [name, {}])),
  ...state,
  tasks: Object.fromEntries(Object.entries(state.tasks ?? {}).map(([id, task]) => [id, {blocked_by: [], ...task}])),
  resources: Object.fromEntries(Object.entries(state.resources ?? {}).map(([id, resource]) => [id, {waiting: [], ...resource}])),
});

/** As `doctor` sends them. */
const FINDINGS = ['cart', 'export', 'search'].map(name => ({kind: 'stale', subject: `agent:studio/acme/${name}`, detail: 'nothing new for 2 hours'}));

/**
 * The page shows a press before the hub has it: waits for `count` of what the hub got, for the
 * caller to compare the whole list, so one too many or a wrong one still fails.
 */
export async function arrived(got: unknown[], count: number) {
  for (const end = Date.now() + 10_000; got.length < count && Date.now() < end; ) await new Promise(next => setTimeout(next, 20));
}

/** `keeps`: the hub keeps a `?wait=` request until its board is another one, as `Board-Wait` says. */
export async function fakeHub(holdMs = 10_000, state: Partial<Board['state']> = {}, {keeps = false} = {}) {
  /** The `/board` requests as they came: their query, without its `since`. */
  const asked: string[] = [];
  /** The `since` of each; null for one that had none. */
  const sinces: (string | null)[] = [];
  /** The boards a `since` can name, by ETag, as they were sent. */
  const sent = new Map<string, string>();
  /** How many answers were changes and not a whole board. */
  let deltas = 0;
  let knowsSince = true;
  let spoils: ((delta: Change[]) => void) | null = null;
  const differs: {page: string; names: string[]}[] = [];
  let isDown = false;
  /** Set by `holdBoard`: what every `/board` request waits for before it is answered. */
  let gate: Promise<void> | null = null;
  let items = inbox();
  let found: Board['findings'] = FINDINGS;
  let version = 0;
  /** Set by `hideOver`: listed only while it has no answer or a pending one, and still answerable. */
  const hidden = new Set<string>();
  let isUnreachable = false;
  /** The page's name and the one the hub says it serves; `null` is a hub from before names. */
  let loads: string | null = null;
  let serves: string | null = null;
  let isReplyLost = false;
  /** Set by `holdReply`: what the reply to a task waits for, once the hub has taken it. */
  let replyGate: Promise<void> | null = null;
  const posts: Record<string, unknown>[] = [];
  const delivered: {ask: string; answer: string}[] = [];
  const tasks: {press: string; text: string}[] = [];
  const retaken: string[] = [];
  let refusesRetake = false;
  const given: NonNullable<Board['given']> = {coordinator: 'agent:studio/acme/coordinator', sent: []};
  const timers = new Set<NodeJS.Timeout>();
  const csp = read('../../src/board-csp.txt');
  const find = (id: unknown) => items.find(i => i.id === id)!;
  const deliver = (id: string, held: string) => {
    const item = find(id);
    if (item.pending?.held !== held) return;
    item.answer = {answer: item.pending.answer, approve: item.pending.approve, avoidable: item.pending.avoidable, acked: null};
    delivered.push({ask: id, answer: item.pending.answer});
    item.pending = null;
    version += 1;
  };
  let holds = 0;
  /** Set by `freeze`: the hub's time then moves only by `advance`. */
  let frozen: number | null = null;
  const now = () => frozen ?? Date.now();

  const server = createServer(async (request, reply) => {
    const path = new URL(request.url!, 'http://hub').pathname;
    // No date: the page would set its countdown by it, and an answer that arrives after a test has
    // moved the clock on names an earlier time. Without one the page takes the hub's clock for its own.
    reply.sendDate = false;
    const json = (status: number, body: object, headers: Record<string, string> = {}) =>
      reply.writeHead(status, {'content-type': 'application/json', ...headers}).end(JSON.stringify(body));
    if (path === '/') {
      const page = boardPage();
      return reply.writeHead(200, {'content-type': 'text/html; charset=utf-8', 'content-security-policy': csp}).end(loads ? page.replace('__BOARD_PAGE__', loads) : page);
    }
    const font = fontAt(path);
    if (font) return reply.writeHead(200, {'content-type': 'font/woff2'}).end(font);
    if (appFile(path) !== undefined) return reply.writeHead(200, {'content-type': 'text/javascript'}).end(appFile(path));
    if (request.headers.authorization !== 'Bearer good') return reply.writeHead(401).end();
    if (path.startsWith('/asks/')) return reply.writeHead(200, {'content-type': 'image/svg+xml'}).end(PICTURE);
    if (path === '/board') {
      if (isDown) return request.socket.destroy();
      const {search, searchParams} = new URL(request.url!, 'http://hub');
      const since = searchParams.get('since');
      // Which finished tasks are asked for (`ended`) is no part of how a request waits.
      asked.push(search.replace(/([?&])ended=1d(&|$)/, (_, before, after) => (after ? before : '')).replace(/([?&])since=[^&]*(&|$)/, (_, before, after) => (after ? before : '')));
      sinces.push(since);
      const waits: Record<string, string> = {...(keeps && {'board-wait': '20'}), ...(serves && {'board-page': serves})};
      const held = request.headers['if-none-match'];
      const until = Date.now() + (keeps ? Number(searchParams.get('wait')) * 1000 : 0);
      while (held === `"${version}"` && Date.now() < until && !isDown && !reply.destroyed) await new Promise(done => setTimeout(done, 20));
      // Here, after any wait: a request already open is held like a new one (#2525).
      if (gate) await gate;
      if (isDown) return request.socket.destroy();
      const etag = `"${version}"`;
      if (held === etag) return reply.writeHead(304, waits).end();
      const board: Board & {worktree_of: object} = {...BOARD, state: whole({...BOARD.state, ...state}), inbox: items.filter(i => !hidden.has(i.id) || !i.answer || i.pending), findings: found, given, worktree_of: {}, images: {first: ['the-two-pricing-pages-side-by-side.svg']}};
      const text = JSON.stringify(board);
      const before = since && sent.get(since);
      if (knowsSince && since !== null) sent.set(etag, text);
      if (!knowsSince || !before) return json(200, board, {etag, ...waits});
      deltas += 1;
      const delta = changes(JSON.parse(before), JSON.parse(text));
      spoils?.(delta);
      return json(200, {since, delta, ...(searchParams.get('whole') === '1' && {whole: board})}, {etag, ...waits});
    }
    if (request.method !== 'POST') return reply.writeHead(404).end();
    // An upload that never ends: its body is read, and nothing answers.
    if (path === '/files') return void request.resume();
    let text = '';
    for await (const chunk of request) text += chunk;
    const body = JSON.parse(text);
    if (isUnreachable) return request.socket.destroy();
    if (path === '/board/differs') {
      differs.push(body);
      return json(200, {});
    }
    if (path === '/board/task') {
      tasks.push(body);
      if (!given.sent.some(g => g.press === body.press)) {
        if (!given.coordinator) return json(409, {error: 'no coordinator is up'});
        given.sent.unshift({id: `t${tasks.length}`, press: body.press, text: body.text, since: ago(0), state: 'sent'});
        version += 1;
      }
      // Taken, and the reply lost on the way back.
      if (isReplyLost) return request.socket.destroy();
      if (replyGate) await replyGate;
      return json(200, {id: given.sent[0].id, duplicate: false});
    }
    if (path === '/board/retake') {
      if (refusesRetake) return json(409, {error: 'neither the asker, its lead nor a coordinator is up to ask again'});
      const answer = given.chats?.answered.find(a => a.ask === body.ask);
      if (!answer) return json(400, {error: `${body.ask} has no answer from a chat`});
      retaken.push(answer.ask);
      given.chats!.answered = [];
      version += 1;
      return json(200, {});
    }
    if (path === '/board/dismiss') {
      if (!given.sent.some(g => g.id === body.id)) return json(400, {error: `no sent task ${body.id}`});
      given.sent.splice(0, given.sent.length, ...given.sent.filter(g => g.id !== body.id));
      version += 1;
      return json(200, {});
    }
    const item = find(body.ask);
    if (path === '/board/undo') {
      if (item.pending?.held !== body.held) return json(409, {error: 'Already sent.', answer: item.answer?.answer});
      item.pending = null;
      version += 1;
      return json(200, {undone: true});
    }
    posts.push(body);
    if (item.pending) {
      const {answer, held, until} = item.pending;
      return answer === body.answer ? json(200, {held, until}) : json(409, {error: 'Another answer is pending.', pending: {answer, held, until}});
    }
    if (item.answer && item.answer.answer !== body.replaces) return json(409, {error: 'This question was answered elsewhere.'});
    const held = `h${++holds}`;
    const until = new Date(now() + holdMs).toISOString();
    item.pending = {answer: body.answer, approve: body.approve, avoidable: body.avoidable, held, until};
    version += 1;
    // Unref: a press that lands after `close` (a test failed with it on its way) must not keep the run alive for the hold.
    if (frozen === null) timers.add(setTimeout(deliver, holdMs, item.id, held).unref());
    return json(200, {held, until});
  });
  await new Promise<void>(done => server.listen(0, '127.0.0.1', done));
  return {
    url: `http://127.0.0.1:${(server.address() as AddressInfo).port}/`,
    posts,
    delivered,
    item: find,
    /** No `/board` request is answered until the returned function is called. */
    holdBoard() {
      let release!: () => void;
      gate = new Promise(done => (release = done));
      return () => {
        gate = null;
        release();
      };
    },
    /** A task is taken and on the board, but its press has no reply until the returned function is called. */
    holdReply() {
      let release!: () => void;
      replyGate = new Promise(done => (release = done));
      return () => {
        replyGate = null;
        release();
      };
    },
    /** The hub sends a pending answer now, as at its deadline: the board is another one. */
    send(id: string) {
      deliver(id, find(id).pending!.held);
    },
    tasks,
    retaken,
    refuseRetake() {
      refusesRetake = true;
    },
    /** The hub serves page `name` from now on; `copy` is what a load then gets, if not that. */
    page(name: string | null, copy = name) {
      serves = name;
      loads = copy;
      version += 1;
    },
    freeze(at: number) {
      timers.forEach(clearTimeout);
      frozen = at;
    },
    /** Moves a frozen clock and sends every answer whose hold is over. */
    advance(ms: number) {
      frozen! += ms;
      for (const {id, pending} of items) if (pending && Date.parse(pending.until) <= frozen!) deliver(id, pending.held);
    },
    /** A change to the task field's part of the board that the next poll sees. */
    given(edit: (now: NonNullable<Board['given']>) => void) {
      edit(given);
      version += 1;
    },
    set replyLost(value: boolean) {
      isReplyLost = value;
    },
    /** What `doctor` found, from the next poll on. */
    finds(findings: Board['findings']) {
      found = findings;
      version += 1;
    },
    /** `/board` leaves `id` out once it is answered and nothing is pending. */
    hideOver(id: string) {
      hidden.add(id);
      version += 1;
    },
    /** A change the next poll sees. */
    change(edit: (items: Item[]) => Item[] | void) {
      items = edit(items) ?? items;
      version += 1;
    },
    asked,
    sinces,
    differs,
    get deltas() {
      return deltas;
    },
    /** The hub started again, or the page slept past what it remembers: it knows no board of before. */
    forget() {
      sent.clear();
      version += 1000;
    },
    /** The hub is one from before `since`: it answers whole boards only. */
    rollBack() {
      knowsSince = false;
      version += 1000;
    },
    /** Every delta goes through `edit` first: a fault of the hub's or of the page's merge. */
    spoil(edit: ((delta: Change[]) => void) | null) {
      spoils = edit;
    },
    /** The hub is gone: every `/board` request, a kept one too, loses its connection. */
    set down(value: boolean) {
      isDown = value;
    },
    set unreachable(value: boolean) {
      isUnreachable = value;
    },
    close() {
      timers.forEach(clearTimeout);
      server.closeAllConnections();
      server.close();
    },
  };
}
