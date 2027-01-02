// The Panes tab on tmux, end to end: the built hub, a tmux server of the test's own (`-L`, never the
// default one), and a real browser. Skipped without `AGENT_FLEET_BIN`, a built `agent-fleet`.
import assert from 'node:assert/strict';
import {execFileSync, spawn} from 'node:child_process';
import {chmodSync, copyFileSync, existsSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync} from 'node:fs';
import {connect, createServer} from 'node:net';
import type {AddressInfo, Socket} from 'node:net';
import {hostname, tmpdir} from 'node:os';
import {join} from 'node:path';
import {test} from 'node:test';
import {chromium, type Page} from 'playwright';

const bin = process.env.AGENT_FLEET_BIN;
const instance = `w${process.pid}`;
const socket = `agent-fleet-${instance}`;
/** The test's own folder, with the server's socket in it: a server that a stopped run leaves in an agent's
 * scratch can be ended by that agent (#3082). */
let room = '';
const tmux = (...args: string[]) => execFileSync('tmux', ['-L', socket, '-f', '/dev/null', ...args], {encoding: 'utf8', env: {...process.env, TMUX_TMPDIR: room}}).trim();

/** A new folder for `room`: in the temp folder, or in `/tmp` where the socket's path would be too long for a Mac. */
function newRoom() {
  const temp = realpathSync(tmpdir());
  const fits = Buffer.byteLength(join(temp, 'pt-XXXXXX', `tmux-${process.getuid!()}`, socket)) <= 103;
  return mkdtempSync(join(fits ? temp : '/tmp', 'pt-'));
}

/** A `bash` named `claude`, so the process tree shows an agent. At its start, and again when `$2` appears,
 * it asks its terminal what a real program may ask, and for mouse and focus reports. It writes what it
 * reads to `$1` and to the screen. */
const AGENT = `stty raw -echo
ask() { printf '\\033[c\\033[>c\\033]11;?\\007\\033[?2004$p\\033[?1000h\\033[?1004h\\033[?1006h'; }
ask
printf 'ready\\r\\n'
(while [ ! -f "$2" ]; do sleep 0.05; done; ask; printf 'asked\\r\\n') &
tee -a "$1"
:
`;

const freePort = () =>
  new Promise<number>(done => {
    const server = createServer().listen(0, '127.0.0.1', () => {
      const {port} = server.address() as AddressInfo;
      server.close(() => done(port));
    });
  });

/** Waits until `done`; `what` may be told when it is not, as the failure is said then. */
async function until(what: string | (() => string | Promise<string>), done: () => boolean | Promise<boolean>) {
  for (const end = Date.now() + 15000; Date.now() < end; await new Promise(next => setTimeout(next, 50))) if (await done()) return;
  assert.fail(`never: ${typeof what === 'string' ? what : await what()}`);
}

type Pane = {port: number; base: string; dir: string; got: string; pane: string; leadPane: string; leadGot: string; read: () => string; leadRead: () => string; answers: string; leadAnswers: string; restart: () => Promise<void>; replace: () => Promise<void>};

/** A hub of its own on a tmux server of its own, with a coordinator and a lead that write down what they read. */
async function withPane(run: (it: Pane) => Promise<void>, {hasField = false} = {}) {
  const dir = (room = newRoom());
  const port = await freePort();
  const base = `http://127.0.0.1:${port}`;
  const got = join(dir, 'got');
  copyFileSync(execFileSync('sh', ['-c', 'command -v bash'], {encoding: 'utf8'}).trim(), join(dir, 'claude'));
  chmodSync(join(dir, 'claude'), 0o755);
  writeFileSync(join(dir, 'agent.sh'), AGENT);
  writeFileSync(join(dir, 'token'), 'good\n', {mode: 0o600});
  let hub: ReturnType<typeof spawn> | undefined;
  try {
    tmux('new-session', '-d', '-s', 's', '-x', '100', '-y', '30', 'sleep 600');
    const pane = tmux('new-window', '-d', '-P', '-F', '#{pane_id}', '-t', '=s:', `${dir}/claude ${dir}/agent.sh ${got} ${dir}/go`);
    tmux('set-option', '-w', '-t', pane, '@fleet', '1');
    tmux('set-option', '-p', '-t', pane, '@fleet_name', 'coordinator');
    // A lead in a window of its own, of another size, for the split.
    const leadGot = join(dir, 'lead-got');
    const leadPane = tmux('new-window', '-d', '-P', '-F', '#{pane_id}', '-t', '=s:', `${dir}/claude ${dir}/agent.sh ${leadGot} ${dir}/lead-go`);
    tmux('set-option', '-w', '-t', leadPane, '@fleet', '1');
    tmux('set-option', '-p', '-t', leadPane, '@fleet_name', 'lead');
    const read = () => (existsSync(got) ? readFileSync(got, 'utf8') : '');
    const leadRead = () => (existsSync(leadGot) ? readFileSync(leadGot, 'utf8') : '');
    // What tmux itself answers, with no browser there.
    await until('tmux answered', () => read().includes('$y'));
    const answers = read();
    await until('tmux answered the lead', () => leadRead().includes('$y'));
    const leadAnswers = leadRead();

    // The message field is off on a computer unless the fleet sets it (#2093).
    if (hasField) writeFileSync(join(dir, 'fleet.toml'), '[hub]\npane_message_field = true\n');
    const start = () => {
      hub = spawn(bin!, ['--instance', instance, '--token-file', join(dir, 'token'), 'hub', '--listen', `127.0.0.1:${port}`], {
        env: {PATH: process.env.PATH, HOME: dir, AGENT_FLEET_HOME: join(dir, 'fleet'), AGENT_FLEET_CONFIG_DIR: dir, TMUX_TMPDIR: dir},
        stdio: 'ignore',
      });
      return until('the hub answers', () => fetch(`${base}/board`, {headers: {authorization: 'Bearer good'}}).then(r => r.ok, () => false));
    };
    await start();
    /** Ends in order, as by its service, and the next one on the same log. */
    const restart = async () => {
      const ended = new Promise(done => hub!.once('exit', done));
      hub!.kill('SIGTERM');
      await ended;
      await start();
    };
    const host = hostname();
    const agent = `agent:${host}/s/coordinator`;
    const post = async (n: number, kind: string, id: string, type: string, data: object) => {
      const event = {id: `01ARZ3NDEKTSV4RRFFQ69G5FA${n}`, v: 1, ts: new Date().toISOString(), actor: {kind, id}, project: 'p', type, data};
      const reply = await fetch(`${base}/events`, {method: 'POST', headers: {authorization: 'Bearer good', 'content-type': 'application/json'}, body: JSON.stringify(event)});
      assert.ok(reply.ok, `${type}: ${reply.status} ${await reply.text()}`);
    };
    await post(0, 'host', `host:${host}`, 'agent.up', {agent, host, kind: 'claude', state: 'idle', pane});
    await post(1, 'agent', agent, 'agent.role', {agent, level: 'root-coordinator'});
    const lead = `agent:${host}/s/lead`;
    await post(2, 'host', `host:${host}`, 'agent.up', {agent: lead, host, kind: 'claude', state: 'idle', pane: leadPane});
    await post(3, 'agent', lead, 'agent.role', {agent: lead, level: 'domain-lead'});

    /** Another agent under the coordinator's name, in its pane. */
    const replace = async () => {
      await post(4, 'host', `host:${host}`, 'agent.down', {agent});
      await post(5, 'host', `host:${host}`, 'agent.up', {agent, host, kind: 'claude', state: 'idle', pane});
    };
    await run({port, base, dir, got, pane, leadPane, leadGot, read, leadRead, answers, leadAnswers, restart, replace});
  } finally {
    hub?.kill();
    try {
      tmux('kill-server');
    } catch {
      // It never started.
    }
    rmSync(dir, {recursive: true, force: true});
  }
}

test('on tmux the coordinator’s pane is shown, typed into, read back and fitted, and a split resizes nothing', {skip: !bin && 'AGENT_FLEET_BIN is not set'}, () =>
  withPane(async ({base, dir, pane, leadPane, read, leadRead, answers, leadAnswers}) => {
    const browser = await chromium.launch();
    try {
      const size = (of = pane) => tmux('display-message', '-p', '-t', of, '#{window_width}x#{window_height}');
      const page = await (await browser.newContext({viewport: {width: 1440, height: 900}})).newPage();
      const problems: string[] = [];
      page.on('pageerror', error => problems.push(error.message));
      await page.goto(`${base}/#tab=panes&token=good`);
      const screen = page.locator('[data-pane] .xterm-rows');
      await screen.getByText('ready').waitFor();

      await page.locator('[data-pane]').click();
      // Asked again while the browser watches: tmux answers, and only tmux.
      writeFileSync(join(dir, 'go'), '');
      await screen.getByText('asked').waitFor();
      await new Promise(next => setTimeout(next, 1000));
      // Attached, tmux also answers the colour query, with its own black.
      const said = () => read().replaceAll('\x1b]11;rgb:0000/0000/0000\x07', '');
      assert.equal(said(), answers + answers);
      await page.keyboard.type('hello');
      await page.keyboard.press('Enter');
      await screen.getByText('hello').waitFor();
      // A click on the screen, with the program asking for mouse reports, types nothing.
      await page.locator('[data-pane]').click({position: {x: 40, y: 40}});
      await page.keyboard.press('Escape');
      await page.keyboard.press('Control+c');
      await page.keyboard.press('ArrowUp');
      await until('the keys arrived', () => read().endsWith('\x1b[A'));
      // Nothing else: the browser answered no query and reported no mouse or focus.
      assert.equal(said().slice(answers.length * 2), 'hello\r\x1b\x03\x1b[A');

      await page.getByRole('button', {name: 'History'}).click();
      await page.getByRole('button', {name: 'Jump to live'}).waitFor();
      await page.getByText('ready').last().waitFor();
      await page.getByRole('button', {name: 'Jump to live'}).click();

      // The composer (#1465): the lines as one paste, then Enter, and no other byte.
      const sofar = read();
      await page.getByRole('textbox', {name: 'Message to the agent'}).fill('from the\ncomposer');
      await page.keyboard.press('Enter');
      await until('the message arrived', () => read().endsWith('composer\r'));
      assert.equal(read(), `${sofar}from the\rcomposer\r`);
      assert.equal(size(), '100x30', 'watching resized nothing');
      // Shift+Enter is Claude's new line, Ctrl+J, and Enter its own (#2093).
      const written = read();
      await page.locator('[data-pane]').click();
      await page.keyboard.press('Shift+Enter');
      await page.keyboard.press('Enter');
      await until('both arrived', () => read().endsWith('\n\r'));
      assert.equal(read(), `${written}\n\r`);
      // Two panes at once: each takes its own typing, and neither window changes size.
      const before = read();
      await page.locator('[data-pane]').click();
      await page.keyboard.press('Alt+d');
      // By name: until the split is drawn, the pane just left is still the focused one.
      await page.locator('[data-split$="/lead"][data-focused] .xterm-rows').getByText('ready').waitFor();
      await page.waitForFunction(() => document.activeElement?.closest('[data-split]')?.getAttribute('data-split')?.endsWith('/lead'));
      await page.keyboard.type('two');
      await until('the lead was typed into', () => leadRead().endsWith('two'));
      await page.keyboard.press('Alt+[');
      await page.keyboard.type('one');
      await until('the coordinator was typed into', () => read().endsWith('one'));
      assert.equal(read(), `${before}one`);
      assert.equal(leadRead(), `${leadAnswers}two`);
      await new Promise(next => setTimeout(next, 500));
      assert.deepEqual([size(), size(leadPane)], ['100x30', '100x30'], 'a split resized nothing');
      await page.keyboard.press('Alt+]');
      await page.keyboard.press('Alt+w');
      await page.locator('[data-split]').nth(1).waitFor({state: 'detached'});
      await page.getByRole('button', {name: 'Fit to this screen'}).click();
      await until('fitted', () => size() !== '100x30');
      await page.getByRole('button', {name: 'Release size'}).click();
      await until('given back', () => size() === '100x30');
      assert.deepEqual(problems, []);
      // Leaving the page leaves no client on the server.
      await page.close();
      await until('no client is left', () => tmux('list-clients') === '');
    } finally {
      await browser.close();
    }
  }, {hasField: true}));

/** What a hub says of typed input, as it stands in the bytes of its frames. */
const ANSWERS = /\{[^{}]*"type":"(?:typed|refused|last|named)"[^{}]*\}/g;

/**
 * A proxy between page and hub whose `silence()` is a network that went away under an open pane: no
 * byte passes either way on the WebSockets open now, and none of them is closed. New ones pass.
 */
async function silentProxy(to: number) {
  let isDown = false;
  const open: {isSilent: boolean; isDeaf: boolean; isSocket: boolean; ends: Socket[]}[] = [];
  /** What was typed and answered on each socket, as the page heard it: the newest number. */
  const answered: number[] = [];
  const startedAt = Date.now();
  const story: string[] = [];
  /** What happened when, in ms: a failure tells it, as the order says who lost what. */
  const note = (what: string) => void story.push(`${Date.now() - startedAt} ${what}`);
  let sockets = 0;
  const server = createServer(from => {
    if (isDown) return void from.destroy();
    const hub = connect(to, '127.0.0.1');
    const pair = {isSilent: false, isDeaf: false, isSocket: false, ends: [from, hub]};
    open.push(pair);
    let socket = 0;
    let rest = '';
    from.on('data', bytes => {
      const head = pair.isSocket ? null : /^GET (\S+)[^]*upgrade: websocket/i.exec(bytes.toString('latin1'));
      if (head) {
        pair.isSocket = true;
        socket = ++sockets;
        note(`socket ${socket} opened: ${head[1].split('?')[0]}`);
      }
      if (!pair.isSilent) hub.write(bytes);
    });
    hub.on('data', bytes => {
      if (pair.isSocket) {
        rest += bytes.toString('latin1');
        for (const [answer] of rest.matchAll(ANSWERS)) {
          const {type, n} = JSON.parse(answer) as {type: string; n: number};
          if (type === 'typed' && !pair.isDeaf) answered[socket] = n;
          note(`socket ${socket}${pair.isDeaf ? ', silent, so not heard' : ''}: ${answer}`);
        }
        // An answer may come in two parts.
        rest = rest.slice(Math.max(rest.lastIndexOf('}') + 1, rest.length - 500));
      }
      if (!pair.isDeaf) from.write(bytes);
    });
    for (const [end, other] of [[from, hub], [hub, from]] as const) {
      end.on('error', () => {});
      end.on('close', () => {
        if (pair.isSocket) note(`socket ${socket} closed by the ${end === hub ? 'hub' : 'page'}`);
        if (!pair.isDeaf) other.destroy();
      });
    }
  });
  await new Promise<void>(done => server.listen(0, '127.0.0.1', done));
  return {
    base: `http://127.0.0.1:${(server.address() as AddressInfo).port}`,
    note,
    story: () => story.join('\n'),
    sockets: () => sockets,
    /** Whether the page heard that all up to `n` is typed, on a socket opened after the first `after`. */
    isAnswered: (n: number, after = 0) => answered.some((upTo, socket) => socket > after && upTo >= n),
    /** What the page types still arrives, and it hears no word of it. */
    deafen: () => open.filter(pair => pair.isSocket).forEach(pair => void (pair.isDeaf = true)),
    silence: () => open.filter(pair => pair.isSocket).forEach(pair => void (pair.isSilent = pair.isDeaf = true)),
    /** Nothing gets through while it is. */
    down: (is: boolean) => void (isDown = is),
    cut: () => open.filter(pair => pair.isSocket).forEach(pair => pair.ends.forEach(end => end.destroy())),
    close: () => {
      open.forEach(pair => pair.ends.forEach(end => end.destroy()));
      server.close();
    },
  };
}

/** The words of `words` (see the test) that are not in `text`, for a failure to name them. */
function missingWords(text: string) {
  const missing = Array.from({length: 120}, (_, i) => String(i).padStart(4, '0') + ' ').filter(word => !text.includes(word));
  return `${120 - missing.length} of 120 words in, missing ${missing.length ? missing.slice(0, 8).join('|') + (missing.length > 8 ? '...' : '') : 'none'}`;
}
/** A page of the pane behind a proxy, ready to be typed into. */
async function behindProxy({port, read}: Pane, run: (page: Page, proxy: Awaited<ReturnType<typeof silentProxy>>) => Promise<void>) {
  const proxy = await silentProxy(port);
  const browser = await chromium.launch();
  try {
    const page = await (await browser.newContext({viewport: {width: 1440, height: 900}})).newPage();
    await page.goto(`${proxy.base}/#tab=panes&token=good`);
    await page.locator('[data-pane] .xterm-rows').getByText('ready').waitFor();
    // This hub's fleet.toml says nothing of the message field: a computer has none (#2093).
    assert.equal(await page.getByRole('textbox', {name: 'Message to the agent'}).count(), 0);
    await page.locator('[data-pane]').click();
    await page.keyboard.type('before');
    await until('it was typed', () => read().endsWith('before'));
    // The pane has a letter before the page has its answer, and a cut between the two names it.
    await until('it was answered', () => proxy.isAnswered('before'.length));
    try {
      await run(page, proxy);
    } catch (error) {
      console.log(`What happened, in ms:\n${proxy.story()}\nthe page says: ${JSON.stringify(await page.locator('[data-unsent]').allTextContents())}`);
      throw error;
    }
  } finally {
    await browser.close();
    proxy.close();
  }
}

test('what is typed into a pane over a network gone silent arrives over the next socket, once', {skip: !bin && 'AGENT_FLEET_BIN is not set'}, () =>
  withPane(it =>
    behindProxy(it, async (page, proxy) => {
      proxy.silence();
      await page.keyboard.type('lost words');
      await page.keyboard.press('Enter');
      await until('it arrived', () => it.read().endsWith('lost words\r'));
      await page.keyboard.type('after');
      await until('it was typed', () => it.read().endsWith('after'));
      assert.equal(it.read().slice(it.answers.length), 'beforelost words\rafter');
      assert.equal(await page.locator('[data-unsent]').count(), 0);
    }),
  ));

test('what is typed while the line is cut and the agent is replaced goes to nobody, and is named', {skip: !bin && 'AGENT_FLEET_BIN is not set'}, () =>
  withPane(it =>
    behindProxy(it, async (page, proxy) => {
      proxy.note('cut');
      proxy.down(true);
      proxy.cut();
      await page.getByText('Connection lost. Reconnecting.').waitFor();
      await page.keyboard.type('for the old one');
      await it.replace();
      proxy.down(false);
      // It stays under the terminal of the one that came.
      await page.waitForResponse(reply => new URL(reply.url()).pathname === '/board/panes', {timeout: 15_000});
      await page.getByText('Typing goes to this pane').or(page.getByText('Watching.')).waitFor({timeout: 15_000});
      await page.locator('[data-unsent]').getByText('Not confirmed as sent: for the old one.').waitFor();
      await page.locator('[data-pane]').click();
      await page.keyboard.type('new');
      await until('it was typed', () => it.read().endsWith('new'));
      assert.equal(it.read().slice(it.answers.length), 'beforenew');
    }),
  ));

test('a hub that ends while the line is silent: what has no answer is named, arrived or not, and nothing is typed twice', {skip: !bin && 'AGENT_FLEET_BIN is not set'}, () =>
  withPane(it =>
    behindProxy(it, async (page, proxy) => {
      proxy.deafen();
      await page.keyboard.type('arrived ');
      await until('it was typed', () => it.read().endsWith('arrived '));
      proxy.silence();
      await page.keyboard.type('and not');
      // No new socket until the next hub is there, however soon the page finds the line silent.
      proxy.down(true);
      await it.restart();
      proxy.down(false);
      await page.locator('[data-unsent]').getByText('Not confirmed as sent: arrived and not.').waitFor();
      await page.keyboard.type('after');
      await until('it was typed', () => it.read().endsWith('after'));
      assert.equal(it.read().slice(it.answers.length), 'beforearrived after');
    }),
  ));

test('600 keys typed while the line is cut, goes silent and the hub is restarted arrive whole, in order, once', {skip: !bin && 'AGENT_FLEET_BIN is not set'}, () =>
  withPane(it =>
    behindProxy(it, async (page, proxy) => {
      const words = Array.from({length: 120}, (_, i) => `${String(i).padStart(4, '0')} `).join('');
      let isTyped = false;
      // The keys the page has taken, counted in the page, for a failure to say how far the typing was.
      await page.evaluate(() => {
        const w = window as Window & {typed?: number};
        w.typed = 0;
        addEventListener('keydown', () => void (w.typed = (w.typed ?? 0) + 1), true);
      });
      const typedSoFar = () => page.evaluate(() => (window as Window & {typed?: number}).typed ?? 0);
      const startedAt = it.read().length;
      const typing = page.keyboard.type(words, {delay: 15}).then(() => (isTyped = true));
      const breaks = [['cut', proxy.cut], ['silence', proxy.silence], ['restart', it.restart]] as const;
      const order: string[] = [];
      let broken = 0;
      // What a failed wait says: the same for the wait after a break and for the wait for the last keys.
      const status = async () => `${it.read().length - startedAt} characters arrived since the typing began, ${await typedSoFar()} keys typed so far, typing ${isTyped ? 'ended' : 'going on'}; breaks in order: ${order.join(' ')}; ${missingWords(it.read().slice(startedAt))}; named as unsent on the page: ${JSON.stringify(await page.locator('[data-unsent]').allTextContents())}; the pane holds ${JSON.stringify(it.read().slice(-40))}`;
      while (!isTyped) {
        const [name, doBreak] = breaks[broken++ % breaks.length];
        order.push(name);
        proxy.note(`${name} begins, ${it.read().length - startedAt} characters are in`);
        const before = proxy.sockets();
        await doBreak();
        proxy.note(`${name} is done`);
        // To where the page hears of its keys on a new socket: a hub that ends while the line is
        // silent cannot say its last word, and what has no answer is named then, not typed. A new
        // key in the pane does not show it: one sent before the silence may land late.
        // Only while keys are still to come: once all are typed, nothing is waited for.
        await until(async () => `keys are answered again: ${await status()}`, () => isTyped || proxy.isAnswered(1, before));
        proxy.note(`keys are answered again, ${it.read().length - startedAt} characters are in`);
        await new Promise(next => setTimeout(next, 300));
      }
      await typing;
      assert.ok(broken >= breaks.length, `${broken} breaks`);
      await until(async () => `the last one arrived: ${await status()}`, () => it.read().endsWith(words.slice(-5)));
      // What each run keeps, printed after the last keys are in: the order of the breaks, the pane's text and the unsent words.
      console.log(`breaks: ${order.join(' ')}; pane: ${JSON.stringify(it.read().slice(it.answers.length))}; unsent: ${JSON.stringify(await page.locator('[data-unsent]').allTextContents())}`);
      assert.deepEqual([it.read().slice(it.answers.length), await page.locator('[data-unsent]').allTextContents()], [`before${words}`, []]);
    }),
  ));
