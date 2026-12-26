// The Panes tab on tmux, end to end: the built hub, a tmux server of the test's own (`-L`, never the
// default one), and a real browser. Skipped without `AGENT_FLEET_BIN`, a built `agent-fleet`.
import assert from 'node:assert/strict';
import {execFileSync, spawn} from 'node:child_process';
import {chmodSync, copyFileSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {connect, createServer} from 'node:net';
import type {AddressInfo, Socket} from 'node:net';
import {hostname, tmpdir} from 'node:os';
import {join} from 'node:path';
import {test} from 'node:test';
import {chromium} from 'playwright';

const bin = process.env.AGENT_FLEET_BIN;
const instance = `web${process.pid}`;
const socket = `agent-fleet-${instance}`;
const tmux = (...args: string[]) => execFileSync('tmux', ['-L', socket, '-f', '/dev/null', ...args], {encoding: 'utf8'}).trim();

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

async function until(what: string, done: () => boolean | Promise<boolean>) {
  for (const end = Date.now() + 15000; Date.now() < end; await new Promise(next => setTimeout(next, 50))) if (await done()) return;
  assert.fail(`never: ${what}`);
}

type Pane = {port: number; base: string; dir: string; got: string; pane: string; leadPane: string; leadGot: string; read: () => string; leadRead: () => string; answers: string; leadAnswers: string};

/** A hub of its own on a tmux server of its own, with a coordinator and a lead that write down what they read. */
async function withPane(run: (it: Pane) => Promise<void>, {hasField = false} = {}) {
  const dir = mkdtempSync(join(tmpdir(), 'panes-tmux-'));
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
    hub = spawn(bin!, ['--instance', instance, '--token-file', join(dir, 'token'), 'hub', '--listen', `127.0.0.1:${port}`], {
      env: {PATH: process.env.PATH, HOME: dir, AGENT_FLEET_HOME: join(dir, 'fleet'), AGENT_FLEET_CONFIG_DIR: dir},
      stdio: 'ignore',
    });
    await until('the hub answers', () => fetch(`${base}/board`, {headers: {authorization: 'Bearer good'}}).then(r => r.ok, () => false));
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

    await run({port, base, dir, got, pane, leadPane, leadGot, read, leadRead, answers, leadAnswers});
  } finally {
    hub?.kill();
    try {
      tmux('kill-server');
    } catch {
      // It never started.
    }
    rmSync(join(process.env.TMUX_TMPDIR ?? '/tmp', `tmux-${process.getuid!()}`, socket), {force: true});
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

/**
 * A proxy between page and hub whose `silence()` is a network that went away under an open pane: no
 * byte passes either way on the WebSockets open now, and none of them is closed. New ones pass.
 */
async function silentProxy(to: number) {
  const open: {isSilent: boolean; isSocket: boolean; ends: Socket[]}[] = [];
  const server = createServer(from => {
    const hub = connect(to, '127.0.0.1');
    const pair = {isSilent: false, isSocket: false, ends: [from, hub]};
    open.push(pair);
    from.on('data', bytes => {
      pair.isSocket ||= /upgrade: websocket/i.test(bytes.toString('latin1'));
      if (!pair.isSilent) hub.write(bytes);
    });
    hub.on('data', bytes => void (pair.isSilent || from.write(bytes)));
    for (const [end, other] of [[from, hub], [hub, from]] as const) {
      end.on('error', () => {});
      end.on('close', () => void (pair.isSilent || other.destroy()));
    }
  });
  await new Promise<void>(done => server.listen(0, '127.0.0.1', done));
  return {
    base: `http://127.0.0.1:${(server.address() as AddressInfo).port}`,
    silence: () => open.filter(pair => pair.isSocket).forEach(pair => void (pair.isSilent = true)),
    close: () => {
      open.forEach(pair => pair.ends.forEach(end => end.destroy()));
      server.close();
    },
  };
}

test('what is typed into a pane over a network gone silent is said to be unsent, and is not sent again', {skip: !bin && 'AGENT_FLEET_BIN is not set'}, () =>
  withPane(async ({port, read, answers}) => {
    const proxy = await silentProxy(port);
    const browser = await chromium.launch();
    try {
      const page = await (await browser.newContext({viewport: {width: 1440, height: 900}})).newPage();
      await page.goto(`${proxy.base}/#tab=panes&token=good`);
      const screen = page.locator('[data-pane] .xterm-rows');
      await screen.getByText('ready').waitFor();
      // This hub's fleet.toml says nothing of the message field: a computer has none (#2093).
      assert.equal(await page.getByRole('textbox', {name: 'Message to the agent'}).count(), 0);
      await page.locator('[data-pane]').click();
      await page.keyboard.type('before');
      await until('it was typed', () => read().endsWith('before'));

      proxy.silence();
      await page.keyboard.type('lost words');
      await page.keyboard.press('Enter');
      const said = page.getByText('Not confirmed as sent');
      const wasSaid = await said.waitFor({timeout: 10_000}).then(() => true, () => false);
      assert.ok(
        wasSaid,
        `10 s after the network went silent the page says ${JSON.stringify(await page.getByText(/Typing goes to|Watching|Connect|Reconnect/).allTextContents())}, ` +
          `its History button is ${(await page.getByRole('button', {name: 'History'}).isEnabled()) ? 'enabled' : 'disabled'}, ` +
          `the pane read ${JSON.stringify(read().slice(answers.length))}, and nothing says that "lost words" did not arrive`,
      );
      assert.match((await said.textContent())!, /lost words\[Enter\]/);
      // A new socket, a whole new screen, and it takes typing: what was lost is not among it.
      await page.getByText('Typing goes to this pane').waitFor();
      await screen.getByText('before').waitFor();
      await page.locator('[data-pane]').click();
      await page.keyboard.type('after');
      await until('it was typed', () => read().endsWith('after'));
      assert.equal(read().slice(answers.length), 'beforeafter');
    } finally {
      await browser.close();
      proxy.close();
    }
  }));
